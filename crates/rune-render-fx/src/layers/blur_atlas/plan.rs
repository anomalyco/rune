//! Eligibility planning, arbitrary-depth isolation ordering, Frame-1 cohort pre-packing (including
//! delayed-only pages) with strict `1.25×` padded-area shrink checking, and unchanged-layer validation.

pub(super) mod reuse;

use self::reuse::LayersBlurAtlasPlanReuseSuperFxExt as _;
use super::super::plan::{Planned, rect_of};
use super::super::*;
use super::pack::{bucket_dim, pack_depth_pages_into, pack_reduced_layout_into};
use super::{
    BlurAtlasPlan, BlurAtlasScratch, BlurTier, MAX_ATLAS_DIM, PackInput, PackedPage,
    axis_aligned_positive_scale, blur_tier,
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

enum FinalizeOutcome {
    Keep,
    Drop,
    Split,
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
        let n = fx.plan.len();
        let has_additive = self.layers.additive.is_some();
        let mut scratch = std::mem::take(&mut fx.blur_atlas.scratch);
        scratch.eligible.clear();
        scratch.eligible.resize(n, false);
        scratch.rects.clear();
        scratch.rects.resize(n, [0i32; 4]);
        let plan = &fx.plan;

        for index in (0..n).rev() {
            let l = plan[index];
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
                || l.fade_stops.is_some()
                || !blend_ok
                || !l.blend_mode.is_normal()
                || !l.filter.is_linear()
                || l.mips
                || !turn_ok
                || l.inline_cutout != cutout::InlineCutout::None
            {
                continue;
            }
            let rect = rect_of(l.edges);
            let width = rect[2] as u32;
            let height = rect[3] as u32;
            if width == 0 || height == 0 || width > atlas_max_dim || height > atlas_max_dim {
                continue;
            }
            let mut ancestor_ok = true;
            let mut p = l.parent;
            while let Some(pi) = p {
                let pl = &plan[pi];
                if pl.planned != Planned::Inline
                    || pl.scroll_fade_blur.is_some()
                    || pl.blend == Blend::PlusLighter
                {
                    ancestor_ok = false;
                    break;
                }
                p = pl.parent;
            }
            if !ancestor_ok {
                continue;
            }
            let mut children_ok = true;
            let mut child = index + 1;
            while child < n && plan[child].begin < l.end {
                let cl = &plan[child];
                if cl.scroll_fade_blur.is_some()
                    || (cl.cache.is_some() && cl.planned == Planned::Hidden)
                {
                    children_ok = false;
                    break;
                }
                child += 1;
            }
            if !children_ok {
                continue;
            }
            let eff_at = self.effects.partition_point(|(at, _)| *at <= l.begin);
            if self.effects.get(eff_at).is_some_and(|(at, _)| *at < l.end) {
                continue;
            }
            #[cfg(feature = "media")]
            if let Some(s) = &self.surfaces {
                let has_surface = (0..s.len()).any(|si| {
                    let b = s.before_instance(si);
                    b > l.begin && b <= l.end
                });
                if has_surface {
                    continue;
                }
            }
            scratch.eligible[index] = true;
            scratch.rects[index] = rect_to_i32(rect);
        }

        for bucket in &mut scratch.by_depth {
            bucket.clear();
        }
        let mut active_depths = 0usize;
        for index in 0..n {
            if !scratch.eligible[index] {
                continue;
            }
            let mut depth = 0usize;
            let mut p = self.layers.fx.layers_ref().unwrap().plan[index].parent;
            while let Some(pi) = p {
                if scratch.eligible[pi] || self.isolates(pi) {
                    depth += 1;
                }
                p = self.layers.fx.layers_ref().unwrap().plan[pi].parent;
            }
            if scratch.by_depth.len() <= depth {
                scratch.by_depth.resize_with(depth + 1, Vec::new);
            }
            scratch.by_depth[depth].push((index, scratch.rects[index]));
            active_depths = active_depths.max(depth + 1);
        }
        if active_depths == 0 && has_cohort {
            if scratch.by_depth.is_empty() {
                scratch.by_depth.push(Vec::new());
            }
            active_depths = 1;
        }

        let mut pages = scratch.take_plan_vec();
        for depth in (0..active_depths).rev() {
            if depth == 0 {
                if scratch.by_depth[0].is_empty() && !has_cohort {
                    continue;
                }
                let active = std::mem::take(&mut scratch.by_depth[0]);
                let base = pages.len();
                let reused = self.try_reuse_depth0_pages(
                    &active,
                    atlas_max_dim,
                    &mut scratch,
                    &mut pages,
                );
                if !reused {
                    self.pack_depth0_with_cohort(&active, atlas_max_dim, &mut scratch, &mut pages);
                }
                scratch.by_depth[0] = active;
                finalize_packed_range(&mut self.layers.fx.layers_mut().unwrap().plan, &mut pages, base, atlas_max_dim, &mut scratch);
                continue;
            }
            if scratch.by_depth[depth].is_empty() {
                continue;
            }
            let base = pages.len();
            scratch.pack_inputs.clear();
            scratch
                .pack_inputs
                .extend(scratch.by_depth[depth].iter().map(|&(li, r)| PackInput {
                    layer_index: li,
                    width: r[2] as u32,
                    height: r[3] as u32,
                }));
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

    /// Validates that `Disposition::BlurAtlas` layer `index` has valid, format/fade-matched atlas,
    /// scratch-pool, composite, and pipeline state on the `can_keep_unchanged_layers` fast path.
    fn can_keep_blur_atlas_layer(&self, index: usize) -> bool {
        let Some(layers) = self.layers.fx.layers_ref() else { return false };
        let layer_fmt = self.layer_format();
        if !self.breakers.blur_atlas.working()
            || !layers.blur_atlas.has_pipelines_for(layer_fmt, self.format, &self.extra)
        {
            return false;
        }
        let Some((page_idx, _)) = layers.blur_atlas.lookup(index) else {
            return false;
        };
        let Some(page) = layers.blur_atlas.active_pages().get(page_idx) else {
            return false;
        };
        let fade_stops = [
            crate::hash_bits::f32_bits(self.fade_stops[0]),
            crate::hash_bits::f32_bits(self.fade_stops[1]),
        ];
        if page.format != layer_fmt
            || !page.capture_valid
            || page.rendered_fade_stops != fade_stops
            || page.composite_binding != self.layers.bindings
        {
            return false;
        }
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
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasPlanFxExt {
    fn plan_blur_atlas(&mut self, p0: bool) -> BlurAtlasPlan;
    fn can_keep_blur_atlas_layer(&self, p0: usize) -> bool;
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