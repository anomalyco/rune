//! Plan draw and present damage against the previous frame.

use super::*;

#[cfg(not(target_arch = "wasm32"))]
mod continuity;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use continuity::ScrollContinuity;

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
    pub(crate) fn can_patch_loop(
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
    pub(crate) fn can_patch_loop_with(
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
    pub(crate) fn plan(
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
    pub(crate) fn plan_with_prefix(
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
    pub(crate) fn plan_with_images_inline(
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
    pub(crate) fn plan_with_images_and_surfaces_inline(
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
    pub(crate) fn most_pct_for_gpu(&mut self, gpu: &crate::render::Gpu) -> u32 {
        let key = gpu.device_key();
        if let Some((cached_key, pct)) = self.most_pct_cache
            && cached_key == key
        {
            return pct;
        }
        let pct = most_pct_for_policy(
            rune_render::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter)),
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
    pub(crate) fn plan_with_images_surfaces_and_scroll_hint_inline(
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
    pub(crate) fn plan_with_images_surfaces_scroll_hint_and_most_inline(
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
        most_pct: u32,
    ) -> InlineImagePlan {
        self.plan_inline_inner(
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
            surface_rects,
            skip_prefix,
            allow_scroll,
            scrolling_hint,
            most_pct,
        )
    }

    /// Like [`Self::plan`], also incorporating in-place `DirtyAtlasRect` updates so same-slot
    /// `Pixels` updates damage only the affected `KIND_IMAGE` rects (or sub-rects) instead of
    /// redrawing the whole window, and skipping a renderer-certified `[0..skip_prefix)`.
    #[allow(clippy::too_many_arguments, dead_code)]
    pub(crate) fn plan_with_images(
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn plan_with(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool,
    ) -> Plan {
        self.plan_with_images_and_whole(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, &[]).plan
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn plan_with_images_and_whole(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect],
    ) -> ImagePlan {
        self.plan_with_images_and_whole_prefix(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, 0)
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn plan_with_images_and_whole_prefix(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize,
    ) -> ImagePlan {
        let inline = self.plan_with_images_and_whole_prefix_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, skip_prefix);
        ImagePlan { plan: inline.plan.into_plan(), first_dirty_image: inline.first_dirty_image }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn plan_with_images_and_whole_prefix_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize,
    ) -> InlineImagePlan {
        self.plan_with_images_and_whole_prefix_scroll_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, skip_prefix, true)
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn plan_with_images_and_whole_prefix_scroll_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize, allow_scroll: bool,
    ) -> InlineImagePlan {
        self.plan_with_images_surfaces_and_whole_prefix_scroll_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, &[], skip_prefix, allow_scroll)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_with_images_surfaces_and_whole_prefix_scroll_inline(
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
        self.plan_inline_inner(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            whole_frames,
            dirty_images,
            surface_rects,
            skip_prefix,
            allow_scroll,
            false,
            MOST_PCT,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_inline_inner(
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
        scrolling_hint: bool,
        most_pct: u32,
    ) -> InlineImagePlan {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.synthetic_present = false;
        }
        if size.0 == 0 || size.1 == 0 {
            #[cfg(not(target_arch = "wasm32"))]
            self.scroll_continuity.clear();
            self.shape = None;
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
        if prev.is_none() || !same_surface {
            self.scroll_continuity.clear();
        }
        let (now, why) = match (
            in_place && !whole_frames,
            crate::render::supports_clear(clear),
            prev,
            same_surface,
            prev_shape.is_some_and(|s| s.fade_stops == fade_bits),
            prev_shape.is_some_and(|s| s.atlas_resets == atlas.resets),
            !glyph_refill,
        ) {
            (false, _, _, _, _, _, _) => (
                InlineArea::All,
                if whole_frames {
                    "whole frames"
                } else {
                    "not in place"
                },
            ),
            (_, false, _, _, _, _, _) => (InlineArea::All, "translucent clear"),
            (_, _, None, _, _, _, _) => (InlineArea::All, "no previous frame"),
            (_, _, _, false, _, _, _) => (InlineArea::All, "new size, colour or swap chain"),
            (_, _, _, _, false, _, _) => (InlineArea::All, "fade stops"),
            (_, _, _, _, _, false, _) => (InlineArea::All, "glyph atlas reset"),
            (_, _, _, _, _, _, false) => (InlineArea::All, "glyph atlas fill"),
            (_, _, Some(last), _, _, _, _) => {
                let mut image_damage_cache: Option<images::ImageDamage> = None;
                #[cfg(not(target_arch = "wasm32"))]
                let active_scroll = self.scroll_continuity.peek(swap, size);
                #[cfg(not(target_arch = "wasm32"))]
                let effective_scrolling_hint = scrolling_hint || active_scroll.is_some();
                #[cfg(not(target_arch = "wasm32"))]
                let prev_delta = active_scroll.and_then(|h| h.last_delta);
                #[cfg(not(target_arch = "wasm32"))]
                let mut preplanned_scroll: Option<(scroll::ScrollPlan, Option<usize>)> = None;
                #[cfg(not(target_arch = "wasm32"))]
                if allow_scroll
                    && surface_rects.is_empty()
                    && !(atlas.dirty_rows && atlas.rasterized == prev_rasterized)
                {
                    match continuity::try_preplan_scroll(
                        last,
                        instances,
                        dirty_images,
                        size,
                        skip_prefix,
                        prev_delta,
                        effective_scrolling_hint,
                        &mut image_damage_cache,
                        &mut self.scratch.clip_stack,
                        &mut self.scratch.suffix_occluders,
                        &mut self.scroll,
                    ) {
                        continuity::PreplanScroll::FastAccept(sp, img_first_idx) => {
                            if img_first_idx.is_some() {
                                first_dirty_image = img_first_idx;
                            }
                            self.scroll_continuity.note_scroll(swap, size, sp.blit.delta());
                            self.seen = Some([
                                sp.blit.dst_x,
                                sp.blit.dst_y,
                                sp.blit.dst_x + sp.blit.width,
                                sp.blit.dst_y + sp.blit.height,
                            ]);
                            self.shape = Some(shape);
                            self.atlas_rasterized = atlas.rasterized;
                            return InlineImagePlan {
                                plan: InlinePlan::ScrollBlit {
                                    blit: sp.blit,
                                    draw: sp.draw,
                                    present: sp.present,
                                },
                                first_dirty_image,
                            };
                        }
                        continuity::PreplanScroll::Deferred(sp, img_first_idx) => {
                            preplanned_scroll = Some((sp, img_first_idx));
                        }
                        continuity::PreplanScroll::None => {}
                    }
                }
                let (now, why, mut seen) = classify_changed_from_inline(
                    last,
                    instances,
                    size,
                    atlas,
                    prev_rasterized,
                    &mut self.scratch,
                    skip_prefix,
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
                if allow_scroll
                    && scroll::worth_trying_scroll(&now, size)
                    && surface_rects.is_empty()
                    && !(atlas.dirty_rows && atlas.rasterized == prev_rasterized)
                    && why != "glyph atlas"
                    && why != "image"
                    && let Some((sp, img_first_idx)) = continuity::try_postplan_scroll(
                        preplanned_scroll.take(),
                        &now,
                        last,
                        instances,
                        dirty_images,
                        size,
                        skip_prefix,
                        prev_delta,
                        &mut image_damage_cache,
                        &mut self.scratch.clip_stack,
                        &mut self.scroll,
                    )
                {
                    if img_first_idx.is_some() {
                        first_dirty_image = img_first_idx;
                    }
                    seen = Some([
                        sp.blit.dst_x,
                        sp.blit.dst_y,
                        sp.blit.dst_x + sp.blit.width,
                        sp.blit.dst_y + sp.blit.height,
                    ]);
                    scroll_plan = Some(sp);
                }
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
                InlineArea::All | InlineArea::Many => self.scroll_continuity.clear(),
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
    pub(crate) fn note_whole(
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
    pub(crate) fn reset(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.scroll_continuity.clear();
            self.synthetic_present = false;
        }
        self.shape = None;
    }

    /// The last frame drew into swap chain `swap` at this size and clear colour: a frame may draw
    /// and present only part of it. False after `reset` or a configure (a new swap chain), so its
    /// first frame, loop-only or not, goes through `plan` and draws whole.
    pub(crate) fn current(&self, size: (u32, u32), clear: [f32; 4], swap: u64) -> bool {
        self.shape
            .is_some_and(|s| s.size == size && s.clear == clear && s.swap == swap)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "plan_tests.rs"]
mod tests;
