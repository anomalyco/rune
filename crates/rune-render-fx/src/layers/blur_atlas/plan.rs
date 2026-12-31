//! Eligibility planning, arbitrary-depth isolation ordering, Frame-1 cohort pre-packing (including
//! delayed-only pages) with strict `1.25×` padded-area shrink checking, and unchanged-layer validation.

pub(super) mod reuse;

use self::reuse::LayersBlurAtlasPlanReuseSuperFxExt as _;
use super::super::plan::{Planned, rect_of};
use super::super::*;
use super::pack::{bucket_dim, pack_depth_pages_into, pack_reduced_layout_into};
use super::{
    AtlasPage, BlurAtlasPlan, BlurAtlasScratch, BlurTier, CaptureCmd, MAX_ATLAS_DIM, PackInput,
    PageCaptureMode, PackedPage, axis_aligned_positive_scale, blur_tier,
};

#[inline]
pub(super) fn rect_to_i32(r: [f32; 4]) -> [i32; 4] {
    [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32]
}

#[inline]
pub(super) fn rect_contains(outer: [i32; 4], inner: [i32; 4]) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[0].saturating_add(inner[2]) <= outer[0].saturating_add(outer[2])
        && inner[1].saturating_add(inner[3]) <= outer[1].saturating_add(outer[3])
}

const FLAG_SELF_OR_ANCESTOR_BAD: u8 = 1 << 0;
const FLAG_BAD_DESCENDANT: u8 = 1 << 1;
const FLAG_SCOPES_BLEND: u8 = 1 << 2;
const FLAG_HAS_CHILD: u8 = 1 << 3;
const FLAG_COUNTS_DEPTH: u8 = 1 << 4;

enum FinalizeOutcome {
    Keep,
    Drop,
    Split,
}

#[inline]
fn eligible_layer_rect(l: &Layer, atlas_max_dim: u32, has_additive: bool) -> Option<[i32; 4]> {
    let blend_ok = l.blend == Blend::SourceOver
        || (l.blend == Blend::PlusLighter && has_additive);
    let turn_ok = l.turn.is_none() || axis_aligned_positive_scale(l.turn).is_some();
    if l.planned != Planned::Inline
        || !(l.blur > 0.0 && l.blur.is_finite())
        || l.cache.is_some()
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.scroll_fade_blur.is_some()
        || l.drop_shadow.is_some()
        || l.render_effect.is_some()
        || l.fade_stops.is_some()
        || !blend_ok
        || !l.blend_mode.is_normal()
        || !l.filter.is_linear()
        || l.mips
        || !turn_ok
        || l.inline_cutout != cutout::InlineCutout::None
    {
        return None;
    }
    let rect = rect_of(l.edges);
    let width = rect[2] as u32;
    let height = rect[3] as u32;
    if width == 0 || height == 0 || width > atlas_max_dim || height > atlas_max_dim {
        return None;
    }
    Some(rect_to_i32(rect))
}

/// Mirrors `Renderer::isolates` in `O(1)` using the precomputed `scopes_blend` flag so depth
/// accumulation never rescans descendants per ancestor.
#[inline]
fn layer_isolates(plan: &[Layer], index: usize, scopes_blend: bool) -> bool {
    let l = &plan[index];
    if matches!(l.inline_cutout, cutout::InlineCutout::Root(_) | cutout::InlineCutout::Child) {
        return false;
    }
    let additive_parent = l.parent.is_some_and(|p| plan[p].blend == Blend::PlusLighter);
    l.isolated
        || scopes_blend
        || !l.blend_mode.is_normal()
        || spec_isolates(
            l.cache.is_some(),
            l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.scroll_fade_blur.is_some()
                || l.drop_shadow.is_some()
                || l.render_effect.is_some()
                || l.fade_stops.is_some(),
            l.opacity,
            l.blend,
            additive_parent,
            l.blur,
            l.fade,
            l.clip,
            l.turn.is_some(),
            l.hole,
        )
}

#[cfg(feature = "media")]
#[inline]
fn has_surface_in_span(sorted_before: &[u32], begin: u32, end: u32) -> bool {
    if sorted_before.is_empty() {
        return false;
    }
    let at = sorted_before.partition_point(|&b| b <= begin);
    sorted_before.get(at).is_some_and(|&b| b <= end)
}

/// Populates `scratch.eligible`, `scratch.rects`, and the flat CSR depth buckets
/// (`scratch.depth_offsets` / `scratch.depth_items`) in `O(N)` over preorder `plan`, preserving
/// ascending `index` order within each depth. Returns the number of active depth levels.
fn collect_eligible_by_depth(
    plan: &[Layer],
    effects: &[(u32, Instance)],
    atlas_max_dim: u32,
    has_additive: bool,
    has_cohort: bool,
    scratch: &mut BlurAtlasScratch,
) -> usize {
    let n = plan.len();
    scratch.eligible.clear();
    scratch.eligible.resize(n, false);
    scratch.rects.clear();
    scratch.rects.resize(n, [0i32; 4]);
    scratch.plan_flags.clear();
    scratch.plan_flags.resize(n, 0);
    scratch.depths.clear();
    scratch.depths.resize(n, 0);
    scratch.depth_offsets.clear();
    scratch.depth_items.clear();

    // Bottom-up pass: propagate disqualifying descendants, direct non-normal blend children, and
    // child presence along parent links (valid because `scan_layer_instance_impl` builds `plan` in
    // DFS preorder with `pi < index`).
    for index in (0..n).rev() {
        let l = &plan[index];
        let Some(pi) = l.parent else { continue };
        debug_assert!(pi < index, "layer plan must be in preorder");
        let cur = scratch.plan_flags[index];
        let mut propagate = FLAG_HAS_CHILD;
        if (cur & FLAG_BAD_DESCENDANT) != 0
            || l.scroll_fade_blur.is_some()
            || (l.cache.is_some() && l.planned == Planned::Hidden)
        {
            propagate |= FLAG_BAD_DESCENDANT;
        }
        if l.planned != Planned::Hidden
            && !l.blend_mode.is_normal()
            && l.begin < plan[pi].end
        {
            propagate |= FLAG_SCOPES_BLEND;
        }
        scratch.plan_flags[pi] |= propagate;
    }

    // Top-down pass: resolve ancestor disqualification, eligibility, isolation depth, and shifted
    // CSR counts (`depth_offsets[d + 2]`) so the scatter pass fills `depth_offsets[0..=depths]`
    // in place without a second offset vector.
    let mut total_eligible = 0usize;
    for index in 0..n {
        let l = &plan[index];
        let mut flags = scratch.plan_flags[index];
        let (ancestor_bad, depth) = match l.parent {
            Some(pi) => {
                let pf = scratch.plan_flags[pi];
                let bad = (pf & FLAG_SELF_OR_ANCESTOR_BAD) != 0;
                let d = if bad {
                    0
                } else {
                    scratch.depths[pi] + u32::from((pf & FLAG_COUNTS_DEPTH) != 0)
                };
                (bad, d)
            }
            None => (false, 0),
        };
        let mut is_eligible = false;
        if !ancestor_bad
            && (flags & FLAG_BAD_DESCENDANT) == 0
            && let Some(rect) = eligible_layer_rect(l, atlas_max_dim, has_additive)
        {
            let eff_at = effects.partition_point(|(at, _)| *at <= l.begin);
            let has_effect = effects.get(eff_at).is_some_and(|(at, _)| *at < l.end);
            #[cfg(feature = "media")]
            let blocked = has_effect || has_surface_in_span(&scratch.media_before, l.begin, l.end);
            #[cfg(not(feature = "media"))]
            let blocked = has_effect;
            if !blocked {
                is_eligible = true;
                scratch.eligible[index] = true;
                scratch.rects[index] = rect;
                let d = depth as usize;
                if scratch.depth_offsets.len() <= d + 2 {
                    scratch.depth_offsets.resize(d + 3, 0);
                }
                scratch.depth_offsets[d + 2] += 1;
                total_eligible += 1;
            }
        }
        let self_bad_ancestor = l.planned != Planned::Inline
            || l.scroll_fade_blur.is_some()
            || l.blend == Blend::PlusLighter;
        if ancestor_bad || self_bad_ancestor {
            flags |= FLAG_SELF_OR_ANCESTOR_BAD;
        } else if (flags & FLAG_HAS_CHILD) != 0
            && (is_eligible || layer_isolates(plan, index, (flags & FLAG_SCOPES_BLEND) != 0))
        {
            flags |= FLAG_COUNTS_DEPTH;
        }
        scratch.plan_flags[index] = flags;
        scratch.depths[index] = depth;
    }

    if total_eligible == 0 {
        if has_cohort {
            scratch.depth_offsets.resize(2, 0);
            return 1;
        }
        return 0;
    }

    let active_depths = scratch.depth_offsets.len() - 2;
    for d in 1..scratch.depth_offsets.len() {
        scratch.depth_offsets[d] += scratch.depth_offsets[d - 1];
    }
    scratch.depth_items.resize(total_eligible, (0, [0; 4]));
    for index in 0..n {
        if scratch.eligible[index] {
            let bucket = scratch.depths[index] as usize + 1;
            let slot = scratch.depth_offsets[bucket];
            scratch.depth_items[slot] = (index, scratch.rects[index]);
            scratch.depth_offsets[bucket] = slot + 1;
        }
    }
    scratch.depth_offsets.truncate(active_depths + 1);
    active_depths
}

/// Fast-path gate for [`Renderer::plan_blur_atlas`]: returns `false` when there is neither a
/// pending cohort reservation nor any inline layer with a positive finite blur sigma, so steady
/// non-blurred frames exit before touching or resizing pooled scratch buffers.
#[inline]
pub(super) fn has_blur_atlas_candidate(plan: &[Layer], has_cohort: bool) -> bool {
    has_cohort
        || plan
            .iter()
            .any(|l| l.planned == Planned::Inline && l.blur > 0.0 && l.blur.is_finite())
}

fn try_finalize_depth_page(
    plan: &mut [Layer],
    page: &mut PackedPage,
    atlas_max_dim: u32,
    scratch: &mut BlurAtlasScratch,
) -> FinalizeOutcome {
    if page.tiles.is_empty() && page.cohort_slots.is_empty() {
        return FinalizeOutcome::Drop;
    }
    let mut direct_max = [0u32; 2];
    scratch.red_inputs.clear();
    for (slot_idx, tile) in page.tiles.iter().enumerate() {
        let sigma = plan[tile.layer_index].blur;
        match blur_tier(sigma, tile.sub_size) {
            BlurTier::Small => {}
            BlurTier::Direct => {
                direct_max[0] = direct_max[0].max(tile.atlas_pos[0] + tile.sub_size[0]);
                direct_max[1] = direct_max[1].max(tile.atlas_pos[1] + tile.sub_size[1]);
            }
            BlurTier::Reduced => {
                let fsize = [tile.sub_size[0] as f32, tile.sub_size[1] as f32];
                let red = layer_blur::reduced_extent(fsize, sigma);
                scratch.red_inputs.push(PackInput {
                    layer_index: slot_idx,
                    width: (red[0].ceil().max(1.0) as u32).min(atlas_max_dim),
                    height: (red[1].ceil().max(1.0) as u32).min(atlas_max_dim),
                });
            }
        }
    }
    if !scratch.red_inputs.is_empty() {
        if let Some(red_size) = pack_reduced_layout_into(
            scratch.red_inputs.as_slice(),
            atlas_max_dim,
            &mut scratch.pack_sort,
            &mut scratch.pack_keep,
            &mut scratch.pack_tiles,
            &mut page.reduced_tiles,
        ) {
            debug_assert_eq!(page.reduced_tiles.len(), scratch.red_inputs.len());
            page.reduced_extent = Some(red_size);
        } else if page.tiles.len() >= 2 {
            return FinalizeOutcome::Split;
        } else {
            return FinalizeOutcome::Drop;
        }
    } else {
        page.reduced_tiles.clear();
        page.reduced_extent = None;
    }
    if direct_max[0] > 0 && direct_max[1] > 0 {
        page.direct_extent = Some(if !page.cohort_slots.is_empty() {
            page.size
        } else {
            [
                bucket_dim(direct_max[0], atlas_max_dim),
                bucket_dim(direct_max[1], atlas_max_dim),
            ]
        });
    } else if page.cohort_slots.iter().any(|cs| cs.needs_direct_scratch) {
        page.cohort_direct_reserve = Some(page.size);
    }
    for tile in &page.tiles {
        plan[tile.layer_index].blur_atlas = true;
    }
    FinalizeOutcome::Keep
}

/// Finalizes Direct and Reduced scratch layouts for `pages[base..]` in place (preserving
/// delayed-only cohort pages that hold `!page.cohort_slots.is_empty()`). Splits pages whose
/// Reduced tiles exceed one reduced layout so Reduced blur is NEVER silently dropped.
pub(super) fn finalize_packed_range(
    plan: &mut [Layer],
    pages: &mut Vec<PackedPage>,
    base: usize,
    atlas_max_dim: u32,
    scratch: &mut BlurAtlasScratch,
) {
    let mut i = base;
    while i < pages.len() {
        match try_finalize_depth_page(plan, &mut pages[i], atlas_max_dim, scratch) {
            FinalizeOutcome::Keep => i += 1,
            FinalizeOutcome::Drop => {
                let page = pages.remove(i);
                scratch.recycle_page(page);
            }
            FinalizeOutcome::Split => {
                let page = pages.remove(i);
                let mid = page.tiles.len() / 2;
                scratch.split_reduced_out.clear();
                for slice in [&page.tiles[..mid], &page.tiles[mid..]] {
                    scratch.pack_inputs.clear();
                    scratch.pack_inputs.extend(slice.iter().map(|t| PackInput {
                        layer_index: t.layer_index,
                        width: t.sub_size[0],
                        height: t.sub_size[1],
                    }));
                    let start = scratch.split_reduced_out.len();
                    pack_depth_pages_into(
                        &scratch.pack_inputs,
                        page.depth,
                        atlas_max_dim,
                        &mut scratch.pack_sort,
                        &mut scratch.pack_keep,
                        &mut scratch.plan_pages_pool,
                        &mut scratch.split_reduced_out,
                    );
                    for sp in &mut scratch.split_reduced_out[start..] {
                        for st in &mut sp.tiles {
                            let r = rect_to_i32(rect_of(plan[st.layer_index].edges));
                            st.capture_rect = r;
                            st.sub_offset = [0, 0];
                            st.sub_size = [r[2] as u32, r[3] as u32];
                        }
                    }
                }
                scratch.recycle_page(page);
                pages.splice(i..i, scratch.split_reduced_out.drain(..));
            }
        }
    }
}

#[inline]
fn blur_atlas_fade_stops(fade_stops: [f32; 2]) -> [u32; 2] {
    [
        crate::hash_bits::f32_bits(fade_stops[0]),
        crate::hash_bits::f32_bits(fade_stops[1]),
    ]
}

#[inline]
fn blur_atlas_page_is_valid(
    page: &AtlasPage,
    layer_fmt: rune_gpu::TextureFormat,
    fade_stops: [u32; 2],
    bindings: u64,
) -> bool {
    page.format == layer_fmt
        && page.capture_valid
        && page.rendered_fade_stops == fade_stops
        && page.composite_binding == bindings
}

#[inline]
fn blur_atlas_page_is_confirmed(
    slabs: &slab::LayerSlabs,
    page: &AtlasPage,
    ctx: descriptor::DescriptorCtx,
    unsubmitted_flush: bool,
) -> bool {
    !unsubmitted_flush
        && !ctx.device_lost
        && page.encoded_lost_gen == ctx.lost_gen
        && page.encoded_error_gen == ctx.error_gen
        && page.encode_sync.is_confirmed()
        && slabs.projection_is_confirmed(page.capture.slab_slot.index(), ctx)
        && page
            .tile_slots
            .iter()
            .flatten()
            .all(|ts| slabs.projection_is_confirmed(ts.slab_slot.index(), ctx))
}

#[inline]
fn blur_atlas_page_cutout_confirmed(
    layers: &Layers,
    page: &AtlasPage,
    ctx: descriptor::DescriptorCtx,
) -> bool {
    !page
        .capture_cmds
        .iter()
        .any(|c| matches!(c, CaptureCmd::InlineCutout { .. }))
        || layers
            .cutout
            .as_ref()
            .is_some_and(|c| c.is_confirmed_for(ctx) && c.get(page.format).is_some())
}

fn blur_atlas_page_scratch_ready(layers: &Layers, page: &AtlasPage) -> bool {
    if page.direct_count > 0 {
        if page.pool_exclusive {
            if layers.blur_pool.primary_texture().is_none()
                || page.direct_main_composite.is_none()
                || !page.direct_comp_uses_pool
                || page.direct_comp_gen != layers.blur_pool.primary_gen()
            {
                return false;
            }
        } else if page.direct_scratch.is_none() || page.direct_main_composite.is_none() {
            return false;
        }
    }
    if page.reduced_count > 0 {
        if layers.blur_pool.primary_view().is_none()
            || page.primary_v_bind.is_none()
            || page.primary_gen != layers.blur_pool.primary_gen()
        {
            return false;
        }
        if page.pool_exclusive {
            if layers.blur_pool.work_view().is_none()
                || page.work_h_bind.is_none()
                || page.work_gen != layers.blur_pool.work_gen()
                || page.reduced_main_composite.is_none()
                || !page.reduced_comp_uses_pool
                || page.reduced_comp_gen != layers.blur_pool.work_gen()
            {
                return false;
            }
        } else if page.reduced_scratch.is_none()
            || page.reduced_scratch_bind.is_none()
            || page.reduced_main_composite.is_none()
        {
            return false;
        }
    }
    true
}

/// Refreshes `capture_mode` and `skip_blur` for every active blur-atlas page on the
/// `layers_kept == true` path. Confirmed pages stay skipped; unconfirmed valid pages only arm
/// `PageCaptureMode::Full` when `capture_cmds_full` holds a complete command stream (and any
/// referenced inline-cutout descriptors are confirmed). Otherwise the page is invalidated and
/// left in `PageCaptureMode::Skip` with `skip_blur = true` so a same-frame encode never clears
/// `page.view` over empty or partial commands before the next re-plan.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_kept_blur_atlas_pages(
    fx: &mut Layers,
    commit: &mut descriptor::DescriptorCommit,
    layer_fmt: rune_gpu::TextureFormat,
    fade_stops: [u32; 2],
    bindings: u64,
    ctx: descriptor::DescriptorCtx,
    unsubmitted_flush: bool,
) {
    let active_pages = fx.blur_atlas.active_pages;
    for page_idx in 0..active_pages {
        let (slot_idx, confirmed, can_full_replay) = {
            let page = &fx.blur_atlas.pages[page_idx];
            let valid = blur_atlas_page_is_valid(page, layer_fmt, fade_stops, bindings);
            let confirmed =
                valid && blur_atlas_page_is_confirmed(&fx.slabs, page, ctx, unsubmitted_flush);
            let can_full_replay = !confirmed
                && valid
                && page.capture_cmds_full
                && blur_atlas_page_cutout_confirmed(fx, page, ctx);
            (page.capture.slab_slot.index(), confirmed, can_full_replay)
        };
        let page = &mut fx.blur_atlas.pages[page_idx];
        if confirmed {
            page.capture_mode = PageCaptureMode::Skip;
            page.skip_blur = true;
        } else if can_full_replay {
            page.capture_mode = PageCaptureMode::Full;
            page.skip_blur = false;
            page.encoded_lost_gen = ctx.lost_gen;
            page.encoded_error_gen = ctx.error_gen;
            page.encode_sync.invalidate();
            fx.slabs.reupload_projection_if_unconfirmed(slot_idx, ctx, commit);
        } else {
            page.invalidate_render_reuse();
            page.capture_mode = PageCaptureMode::Skip;
            page.skip_blur = true;
            fx.slabs.reupload_projection_if_unconfirmed(slot_idx, ctx, commit);
        }
        if page.capture_mode != PageCaptureMode::Skip {
            for ts in page.tile_slots.iter().flatten() {
                fx.slabs
                    .reupload_projection_if_unconfirmed(ts.slab_slot.index(), ctx, commit);
            }
        }
    }
}

impl LayersBlurAtlasPlanFxExt for crate::Renderer {

    /// Identifies all eligible blurred layers (`N >= 1`, explicit `El::blur`, `Transition::blur`,
    /// real tiles with non-plain descendants, axis-aligned positive scale turns, nested blurred
    /// layers, and Frame-1 delayed cohort reservations) and packs them depth-by-depth (inner first).
    fn plan_blur_atlas(&mut self, isolate: bool) -> BlurAtlasPlan {
        let has_cohort = !self.layers.blur_cohort.is_empty();
        let layer_fmt = self.layer_format();
        let Some(fx) = self.layers.fx.layers_ref() else {
            return BlurAtlasPlan::default();
        };
        if !isolate
            || fx.blur.is_none()
            || !self.breakers.blur_atlas.working()
            // `Renderer` retains no `Device` handle; `is_dx12_warp` is cached from
            // `rune_gpu::present_policy::is_dx12_warp(&device.adapter_info())` on
            // `BlurAtlasPipelines` so `Backend::Noop` (`DeviceType::Cpu`) still plans normally.
            || fx
                .blur_atlas
                .pipelines
                .as_ref()
                .is_some_and(super::BlurAtlasPipelines::is_dx12_warp)
            || !fx.blur_atlas.has_pipelines_for(
                layer_fmt,
                self.format,
                &self.extra,
            )
            || (fx.plan.is_empty() && !has_cohort)
        {
            return BlurAtlasPlan::default();
        }
        let atlas_max_dim = self.effective_atlas_max_dim();
        let fx = self.layers.fx.layers_mut().unwrap();
        if atlas_max_dim == 0 || !has_blur_atlas_candidate(&fx.plan, has_cohort) {
            return BlurAtlasPlan::default();
        }
        let has_additive = self.layers.additive.is_some();
        let mut scratch = std::mem::take(&mut fx.blur_atlas.scratch);
        #[cfg(feature = "media")]
        {
            // `SurfaceRenderer::prepare` preserves caller order without sorting, so collect into
            // a pooled buffer and sort only when out of order before binary-searching per layer.
            scratch.media_before.clear();
            if let Some(s) = &self.surfaces {
                let count = s.len();
                scratch.media_before.reserve(count);
                let mut sorted = true;
                let mut prev = 0u32;
                for si in 0..count {
                    let b = s.before_instance(si);
                    if si > 0 && b < prev {
                        sorted = false;
                    }
                    prev = b;
                    scratch.media_before.push(b);
                }
                if !sorted {
                    rune_core::sort::sort_u32(&mut scratch.media_before);
                }
            }
        }
        let active_depths = collect_eligible_by_depth(
            &fx.plan,
            &self.effects,
            atlas_max_dim,
            has_additive,
            has_cohort,
            &mut scratch,
        );

        let mut pages = scratch.take_plan_vec();
        for depth in (0..active_depths).rev() {
            let start = scratch.depth_offsets[depth];
            let end = scratch.depth_offsets[depth + 1];
            if depth == 0 {
                if start == end && !has_cohort {
                    continue;
                }
                let depth_items = std::mem::take(&mut scratch.depth_items);
                let active = &depth_items[start..end];
                let base = pages.len();
                let reused = self.try_reuse_depth0_pages(
                    active,
                    atlas_max_dim,
                    &mut scratch,
                    &mut pages,
                );
                if !reused {
                    self.pack_depth0_with_cohort(active, atlas_max_dim, &mut scratch, &mut pages);
                }
                scratch.depth_items = depth_items;
                finalize_packed_range(&mut self.layers.fx.layers_mut().unwrap().plan, &mut pages, base, atlas_max_dim, &mut scratch);
                continue;
            }
            if start == end {
                continue;
            }
            let base = pages.len();
            scratch.pack_inputs.clear();
            scratch.pack_inputs.extend(
                scratch.depth_items[start..end]
                    .iter()
                    .map(|&(li, r)| PackInput {
                        layer_index: li,
                        width: r[2] as u32,
                        height: r[3] as u32,
                    }),
            );
            pack_depth_pages_into(
                &scratch.pack_inputs,
                depth as u16,
                atlas_max_dim,
                &mut scratch.pack_sort,
                &mut scratch.pack_keep,
                &mut scratch.plan_pages_pool,
                &mut pages,
            );
            for page in &mut pages[base..] {
                for tile in &mut page.tiles {
                    let r = scratch.rects[tile.layer_index];
                    tile.capture_rect = r;
                    tile.sub_offset = [0, 0];
                    tile.sub_size = [r[2] as u32, r[3] as u32];
                }
            }
            finalize_packed_range(&mut self.layers.fx.layers_mut().unwrap().plan, &mut pages, base, atlas_max_dim, &mut scratch);
        }
        self.layers.fx.layers_mut().unwrap().blur_atlas.scratch = scratch;
        BlurAtlasPlan { pages }
    }

    /// Validates that `Disposition::BlurAtlas` layer `index` has valid, confirmed, format/fade-
    /// matched atlas, scratch-pool, composite, and pipeline state on the
    /// `can_keep_unchanged_layers` fast path. Uses `checked_pages` (for `page_idx < 64`) so each
    /// active atlas page is validated at most once per call.
    fn can_keep_blur_atlas_layer(
        &self,
        index: usize,
        ctx: descriptor::DescriptorCtx,
        unsubmitted_flush: bool,
        checked_pages: &mut u64,
    ) -> bool {
        let Some(layers) = self.layers.fx.layers_ref() else { return false };
        let Some((page_idx, _)) = layers.blur_atlas.lookup(index) else {
            return false;
        };
        let bit = if page_idx < 64 { 1u64 << page_idx } else { 0 };
        if bit != 0 && (*checked_pages & bit) != 0 {
            return true;
        }
        let layer_fmt = self.layer_format();
        if *checked_pages == 0
            && (!self.breakers.blur_atlas.working()
                || !layers.blur_atlas.has_pipelines_for(layer_fmt, self.format, &self.extra))
        {
            return false;
        }
        let Some(page) = layers.blur_atlas.active_pages().get(page_idx) else {
            return false;
        };
        let fade_stops = blur_atlas_fade_stops(self.fade_stops);
        if !blur_atlas_page_is_valid(page, layer_fmt, fade_stops, self.layers.bindings)
            || !blur_atlas_page_is_confirmed(&layers.slabs, page, ctx, unsubmitted_flush)
            || !blur_atlas_page_scratch_ready(layers, page)
        {
            return false;
        }
        *checked_pages |= bit;
        true
    }

    /// Whether every active blur-atlas page is safe to keep across a `cycle_leaves_layers()`
    /// loop frame without re-planning: each page must be valid with ready scratch, and either
    /// confirmed (skipping capture) or holding a complete `Full` capture command stream (with
    /// confirmed inline-cutout descriptors if referenced).
    fn can_keep_blur_atlas_pages_on_loop(&self, staging: &rune_staging::Staging) -> bool {
        let Some(layers) = self.layers.fx.layers_ref() else { return true };
        if !layers.blur_atlas.has_active() {
            return true;
        }
        let layer_fmt = self.layer_format();
        if !self.breakers.blur_atlas.working()
            || !layers.blur_atlas.has_pipelines_for(layer_fmt, self.format, &self.extra)
        {
            return false;
        }
        let ctx = self.descriptor_ctx(staging);
        let unsubmitted_flush = self
            .uploads
            .unsubmitted_flush
            .load(std::sync::atomic::Ordering::Acquire);
        let fade_stops = blur_atlas_fade_stops(self.fade_stops);
        let bindings = self.layers.bindings;
        layers.blur_atlas.active_pages().iter().all(|page| {
            blur_atlas_page_is_valid(page, layer_fmt, fade_stops, bindings)
                && blur_atlas_page_scratch_ready(layers, page)
                && (blur_atlas_page_is_confirmed(&layers.slabs, page, ctx, unsubmitted_flush)
                    || (page.capture_cmds_full
                        && blur_atlas_page_cutout_confirmed(layers, page, ctx)))
        })
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasPlanFxExt {
    fn plan_blur_atlas(&mut self, p0: bool) -> BlurAtlasPlan;
    fn can_keep_blur_atlas_layer(
        &self,
        p0: usize,
        p1: descriptor::DescriptorCtx,
        p2: bool,
        p3: &mut u64,
    ) -> bool;
    fn can_keep_blur_atlas_pages_on_loop(&self, p0: &rune_staging::Staging) -> bool;
}

impl LayersBlurAtlasPlanPrivFxExt for crate::Renderer {
    #[inline]
    fn effective_atlas_max_dim(&self) -> u32 {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(ov) = self.layers.fx.layers_ref().and_then(|fx| fx.blur_atlas.max_atlas_dim_override) {
            return ov.min(self.max_texture_dim);
        }
        self.max_texture_dim.min(MAX_ATLAS_DIM)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersBlurAtlasPlanPrivFxExt {
    fn effective_atlas_max_dim(&self) -> u32;
}