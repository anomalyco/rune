//! Eligibility planning, arbitrary-depth isolation ordering, Frame-1 cohort pre-packing (including
//! delayed-only pages) with strict `1.25×` padded-area shrink checking, and unchanged-layer validation.

use super::super::plan::{Planned, rect_of};
use super::super::*;
use super::pack::{
    CohortSlotPlacement, area_u64, bucket_dim, pack_depth_pages, pack_reduced_layout,
    padded_tile_area, within_shrink_budget,
};
use super::{
    BlurAtlasPlan, BlurTier, MAX_ATLAS_DIM, PackInput, PackedPage, PackedTile,
    axis_aligned_positive_scale, blur_tier,
};

#[inline]
fn rect_to_i32(r: [f32; 4]) -> [i32; 4] {
    [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32]
}

#[inline]
fn rect_contains(outer: [i32; 4], inner: [i32; 4]) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[0].saturating_add(inner[2]) <= outer[0].saturating_add(outer[2])
        && inner[1].saturating_add(inner[3]) <= outer[1].saturating_add(outer[3])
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

impl Renderer {
    #[inline]
    fn effective_atlas_max_dim(&self) -> u32 {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(ov) = self.layers.blur_atlas.max_atlas_dim_override {
            return ov.min(self.max_texture_dim);
        }
        self.max_texture_dim.min(MAX_ATLAS_DIM)
    }

    /// Finalizes Direct and Reduced scratch layouts for `page` (preserving delayed-only cohort
    /// pages that hold `!page.cohort_slots.is_empty()`). Splits pages whose Reduced tiles exceed
    /// one reduced layout so Reduced blur is NEVER silently dropped.
    fn finalize_depth_page(
        &mut self,
        mut page: PackedPage,
        atlas_max_dim: u32,
        red_inputs: &mut Vec<PackInput>,
        out: &mut Vec<PackedPage>,
    ) {
        if page.tiles.is_empty() && page.cohort_slots.is_empty() {
            return;
        }
        let mut direct_max = [0u32; 2];
        red_inputs.clear();
        for (slot_idx, tile) in page.tiles.iter().enumerate() {
            let sigma = self.layers.plan[tile.layer_index].blur;
            match blur_tier(sigma, tile.sub_size) {
                BlurTier::Small => {}
                BlurTier::Direct => {
                    direct_max[0] = direct_max[0].max(tile.atlas_pos[0] + tile.sub_size[0]);
                    direct_max[1] = direct_max[1].max(tile.atlas_pos[1] + tile.sub_size[1]);
                }
                BlurTier::Reduced => {
                    let fsize = [tile.sub_size[0] as f32, tile.sub_size[1] as f32];
                    let red = layer_blur::reduced_extent(fsize, sigma);
                    red_inputs.push(PackInput {
                        layer_index: slot_idx,
                        width: (red[0].ceil().max(1.0) as u32).min(atlas_max_dim),
                        height: (red[1].ceil().max(1.0) as u32).min(atlas_max_dim),
                    });
                }
            }
        }
        if !red_inputs.is_empty() {
            if let Some((red_packed, red_size)) =
                pack_reduced_layout(red_inputs.as_slice(), atlas_max_dim)
            {
                debug_assert_eq!(red_packed.len(), red_inputs.len());
                page.reduced_tiles = red_packed;
                page.reduced_extent = Some(red_size);
            } else if page.tiles.len() >= 2 {
                let mid = page.tiles.len() / 2;
                let make_sub = |slice: &[PackedTile]| -> Vec<PackedPage> {
                    let inputs: Vec<PackInput> = slice
                        .iter()
                        .map(|t| PackInput {
                            layer_index: t.layer_index,
                            width: t.sub_size[0],
                            height: t.sub_size[1],
                        })
                        .collect();
                    let mut sub_pages = pack_depth_pages(&inputs, page.depth, atlas_max_dim);
                    for sp in &mut sub_pages {
                        for st in &mut sp.tiles {
                            let r = rect_to_i32(rect_of(self.layers.plan[st.layer_index].edges));
                            st.capture_rect = r;
                            st.sub_offset = [0, 0];
                            st.sub_size = [r[2] as u32, r[3] as u32];
                        }
                    }
                    sub_pages
                };
                for sub in make_sub(&page.tiles[..mid])
                    .into_iter()
                    .chain(make_sub(&page.tiles[mid..]))
                {
                    self.finalize_depth_page(sub, atlas_max_dim, red_inputs, out);
                }
                return;
            } else {
                return;
            }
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
            self.layers.plan[tile.layer_index].blur_atlas = true;
        }
        out.push(page);
    }

    /// Attempts to reuse existing depth-0 cohort or captured-tile page layout(s) so pure scale /
    /// opacity / shrinking-σ frames and waking staggered cohort tiles never repack or re-capture
    /// existing tiles, while shrinking immediately whenever actual `reserved_padded_area` drops
    /// past `1.25×` of physical texture area.
    fn try_reuse_depth0_pages(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
    ) -> Option<Vec<PackedPage>> {
        let layer_fmt = self.layer_format();
        let depth0_pages: Vec<&super::AtlasPage> = self
            .layers
            .blur_atlas
            .active_pages()
            .iter()
            .filter(|p| p.depth == 0 && p.format == layer_fmt && p.capture_valid)
            .collect();
        if depth0_pages.is_empty() {
            return None;
        }

        // 1. Cohort-backed stable layout reuse across 1..N depth-0 pages (including delayed-only pages).
        let cohort = &self.layers.blur_atlas.cohort;
        if !cohort.is_empty() && depth0_pages.iter().all(|p| !p.cohort_layout.is_empty()) {
            let mut per_page_tiles: Vec<Vec<PackedTile>> = vec![Vec::new(); depth0_pages.len()];
            let mut matched_slots: Vec<Vec<bool>> = depth0_pages
                .iter()
                .map(|p| vec![false; p.cohort_layout.len()])
                .collect();
            for &(layer_index, r) in active {
                let mut best: Option<(usize, usize, i64)> = None;
                for (pi, page) in depth0_pages.iter().enumerate() {
                    for (si, slot) in page.cohort_layout.iter().enumerate() {
                        if matched_slots[pi][si] || !rect_contains(slot.rect, r) {
                            continue;
                        }
                        let slack = i64::from(slot.rect[2] - r[2]) + i64::from(slot.rect[3] - r[3]);
                        if best.is_none_or(|(_, _, bs)| slack < bs) {
                            best = Some((pi, si, slack));
                        }
                    }
                }
                let (pi, si, _) = best?;
                matched_slots[pi][si] = true;
                let slot = depth0_pages[pi].cohort_layout[si];
                per_page_tiles[pi].push(PackedTile {
                    layer_index,
                    atlas_pos: slot.atlas_pos,
                    size: slot.size,
                    capture_rect: slot.rect,
                    sub_offset: [(r[0] - slot.rect[0]) as u32, (r[1] - slot.rect[1]) as u32],
                    sub_size: [r[2] as u32, r[3] as u32],
                });
            }

            let mut per_page_reserved = vec![0u64; depth0_pages.len()];
            let mut per_page_live_count = vec![0usize; depth0_pages.len()];
            for cs in cohort {
                let mut found = false;
                for (pi, page) in depth0_pages.iter().enumerate() {
                    if let Some(placed) = page
                        .cohort_layout
                        .iter()
                        .find(|p| p.node_id == cs.node_id && rect_contains(p.rect, cs.rect))
                    {
                        per_page_reserved[pi] =
                            per_page_reserved[pi].saturating_add(padded_tile_area(placed.size));
                        per_page_live_count[pi] += 1;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return None;
                }
            }

            // Enforce strict 1.25× bound directly against actual `reserved_padded_area` on every
            // page (allowing exact-unchanged single-tile bucket floor so a 1-tile cohort never thrashes).
            let mut out = Vec::with_capacity(depth0_pages.len());
            for (pi, page) in depth0_pages.iter().enumerate() {
                let have_tex = [page.texture.width(), page.texture.height()];
                if have_tex[0] > atlas_max_dim || have_tex[1] > atlas_max_dim {
                    return None;
                }
                let reserved = per_page_reserved[pi];
                let unchanged_cohort = per_page_live_count[pi] == page.cohort_layout.len()
                    && have_tex == page.active_size;
                if !unchanged_cohort && area_u64(have_tex).saturating_mul(4) > reserved.saturating_mul(5) {
                    return None;
                }
                if per_page_tiles[pi].is_empty() && per_page_live_count[pi] == 0 {
                    continue;
                }
                per_page_tiles[pi].sort_unstable_by_key(|t| t.layer_index);
                let cohort_slots: Vec<CohortSlotPlacement> = page
                    .cohort_layout
                    .iter()
                    .map(|&placed| CohortSlotPlacement {
                        needs_direct_scratch: cohort
                            .iter()
                            .find(|cs| cs.node_id == placed.node_id)
                            .is_some_and(|cs| cs.needs_direct_scratch),
                        ..placed
                    })
                    .collect();
                out.push(PackedPage {
                    depth: 0,
                    size: page.active_size,
                    reserved_padded_area: reserved,
                    tiles: std::mem::take(&mut per_page_tiles[pi]),
                    cohort_slots,
                    direct_extent: None,
                    cohort_direct_reserve: None,
                    reduced_tiles: Vec::new(),
                    reduced_extent: None,
                });
            }
            return (!out.is_empty()).then_some(out);
        }

        // 2. Non-cohort sub-rect capture reuse (e.g. static or direct-prepared blur shrinking σ).
        if depth0_pages.len() == 1 {
            let prev = depth0_pages[0];
            let have_tex = [prev.texture.width(), prev.texture.height()];
            if have_tex[0] <= atlas_max_dim
                && have_tex[1] <= atlas_max_dim
                && prev.occupied_tiles.len() == active.len()
                && !prev.occupied_tiles.is_empty()
            {
                let mut matched = vec![false; prev.occupied_tiles.len()];
                let mut tiles = Vec::with_capacity(active.len());
                let mut active_padded_area = 0u64;
                let mut tight_w = 0u32;
                let mut tight_h = 0u32;
                for &(layer_index, r) in active {
                    let mut best: Option<(usize, i64)> = None;
                    for (oi, occ) in prev.occupied_tiles.iter().enumerate() {
                        if matched[oi] || !rect_contains(occ.captured_rect, r) {
                            continue;
                        }
                        let slack = i64::from(occ.captured_rect[2] - r[2])
                            + i64::from(occ.captured_rect[3] - r[3]);
                        if best.is_none_or(|(_, bs)| slack < bs) {
                            best = Some((oi, slack));
                        }
                    }
                    let (oi, _) = best?;
                    matched[oi] = true;
                    let occ = prev.occupied_tiles[oi];
                    let sub_size = [r[2] as u32, r[3] as u32];
                    active_padded_area = active_padded_area.saturating_add(padded_tile_area(sub_size));
                    tight_w = tight_w.max(sub_size[0]);
                    tight_h = tight_h.max(sub_size[1]);
                    tiles.push(PackedTile {
                        layer_index,
                        atlas_pos: occ.atlas_pos,
                        size: occ.size,
                        capture_rect: occ.captured_rect,
                        sub_offset: [
                            (r[0] - occ.captured_rect[0]) as u32,
                            (r[1] - occ.captured_rect[1]) as u32,
                        ],
                        sub_size,
                    });
                }
                let min_need = [bucket_dim(tight_w, atlas_max_dim), bucket_dim(tight_h, atlas_max_dim)];
                if !within_shrink_budget(have_tex, min_need, active_padded_area, atlas_max_dim) {
                    return None;
                }
                tiles.sort_unstable_by_key(|t| t.layer_index);
                return Some(vec![PackedPage {
                    depth: 0,
                    size: prev.active_size,
                    reserved_padded_area: active_padded_area,
                    tiles,
                    cohort_slots: Vec::new(),
                    direct_extent: None,
                    cohort_direct_reserve: None,
                    reduced_tiles: Vec::new(),
                    reduced_extent: None,
                }]);
            }
        }
        None
    }

    /// Packs depth-0 active tiles together with ALL viewport-visible delayed cohort reservations
    /// (preserving delayed-only pages too!) so Frame 1 allocates the full cohort once with zero
    /// mid-entrance reallocations.
    fn pack_depth0_with_cohort(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
    ) -> Vec<PackedPage> {
        let cohort = &self.layers.blur_atlas.cohort;
        if cohort.is_empty() {
            let inputs: Vec<PackInput> = active
                .iter()
                .map(|&(li, r)| PackInput {
                    layer_index: li,
                    width: r[2] as u32,
                    height: r[3] as u32,
                })
                .collect();
            let mut pages = pack_depth_pages(&inputs, 0, atlas_max_dim);
            for page in &mut pages {
                for tile in &mut page.tiles {
                    let r = rect_to_i32(rect_of(self.layers.plan[tile.layer_index].edges));
                    tile.capture_rect = r;
                    tile.sub_offset = [0, 0];
                    tile.sub_size = [r[2] as u32, r[3] as u32];
                }
            }
            return pages;
        }

        let n_plan = self.layers.plan.len();
        let mut used_cohort = vec![false; cohort.len()];
        let mut inputs: Vec<PackInput> = Vec::with_capacity(active.len() + cohort.len());
        let mut active_meta: Vec<(usize, [i32; 4], [i32; 4], Option<(u64, bool)>)> =
            Vec::with_capacity(active.len());

        for &(li, r) in active {
            let mut best: Option<(usize, i64)> = None;
            for (ci, cs) in cohort.iter().enumerate() {
                if used_cohort[ci] || !rect_contains(cs.rect, r) {
                    continue;
                }
                let cw = cs.rect[2] as u32;
                let ch = cs.rect[3] as u32;
                if cw == 0 || ch == 0 || cw > atlas_max_dim || ch > atlas_max_dim {
                    continue;
                }
                let slack = i64::from(cs.rect[2] - r[2]) + i64::from(cs.rect[3] - r[3]);
                if best.is_none_or(|(_, bs)| slack < bs) {
                    best = Some((ci, slack));
                }
            }
            if let Some((ci, _)) = best {
                used_cohort[ci] = true;
                let cs = cohort[ci];
                inputs.push(PackInput {
                    layer_index: li,
                    width: cs.rect[2] as u32,
                    height: cs.rect[3] as u32,
                });
                active_meta.push((li, cs.rect, r, Some((cs.node_id, cs.needs_direct_scratch))));
            } else {
                inputs.push(PackInput {
                    layer_index: li,
                    width: r[2] as u32,
                    height: r[3] as u32,
                });
                active_meta.push((li, r, r, None));
            }
        }
        for (ci, cs) in cohort.iter().enumerate() {
            if used_cohort[ci] {
                continue;
            }
            let cw = cs.rect[2] as u32;
            let ch = cs.rect[3] as u32;
            if cw > 0 && ch > 0 && cw <= atlas_max_dim && ch <= atlas_max_dim {
                inputs.push(PackInput {
                    layer_index: n_plan + ci,
                    width: cw,
                    height: ch,
                });
            }
        }

        let mut pages = pack_depth_pages(&inputs, 0, atlas_max_dim);
        for page in &mut pages {
            let mut real_tiles = Vec::with_capacity(page.tiles.len());
            let mut placements = Vec::with_capacity(page.tiles.len());
            for t in page.tiles.drain(..) {
                if t.layer_index < n_plan {
                    let (_, cap_rect, sub_rect, node_id) = active_meta
                        .iter()
                        .find(|&&(li, ..)| li == t.layer_index)
                        .copied()
                        .unwrap();
                    if let Some((nid, needs_direct_scratch)) = node_id {
                        placements.push(CohortSlotPlacement {
                            node_id: nid,
                            rect: cap_rect,
                            atlas_pos: t.atlas_pos,
                            size: t.size,
                            needs_direct_scratch,
                        });
                    }
                    real_tiles.push(PackedTile {
                        layer_index: t.layer_index,
                        atlas_pos: t.atlas_pos,
                        size: t.size,
                        capture_rect: cap_rect,
                        sub_offset: [
                            (sub_rect[0] - cap_rect[0]) as u32,
                            (sub_rect[1] - cap_rect[1]) as u32,
                        ],
                        sub_size: [sub_rect[2] as u32, sub_rect[3] as u32],
                    });
                } else {
                    let cs = cohort[t.layer_index - n_plan];
                    placements.push(CohortSlotPlacement {
                        node_id: cs.node_id,
                        rect: cs.rect,
                        atlas_pos: t.atlas_pos,
                        size: t.size,
                        needs_direct_scratch: cs.needs_direct_scratch,
                    });
                }
            }
            real_tiles.sort_unstable_by_key(|t| t.layer_index);
            page.tiles = real_tiles;
            page.cohort_slots = placements;
        }
        // Preserve delayed-only cohort pages so Frame 1 pre-allocates every cohort page once.
        pages.retain(|p| !p.tiles.is_empty() || !p.cohort_slots.is_empty());
        pages
    }

    /// Identifies all eligible blurred layers (`N >= 1`, explicit `El::blur`, `Transition::blur`,
    /// real tiles with non-plain descendants, axis-aligned positive scale turns, nested blurred
    /// layers, and Frame-1 delayed cohort reservations) and packs them depth-by-depth (inner first).
    pub fn plan_blur_atlas(&mut self, isolate: bool) -> BlurAtlasPlan {
        let has_cohort = !self.layers.blur_atlas.cohort.is_empty();
        if !isolate
            || self.layers.blur.is_none()
            || !self.breakers.blur_atlas.working()
            || !self.layers.blur_atlas.has_pipelines_for(
                self.layer_format(),
                self.format,
                &self.extra,
            )
            || (self.layers.plan.is_empty() && !has_cohort)
        {
            return BlurAtlasPlan::default();
        }
        let atlas_max_dim = self.effective_atlas_max_dim();
        if atlas_max_dim == 0 || !has_blur_atlas_candidate(&self.layers.plan, has_cohort) {
            return BlurAtlasPlan::default();
        }
        let n = self.layers.plan.len();
        let has_additive = self.layers.additive.is_some();
        let mut scratch = std::mem::take(&mut self.layers.blur_atlas.scratch);
        scratch.eligible.clear();
        scratch.eligible.resize(n, false);
        scratch.rects.clear();
        scratch.rects.resize(n, [0i32; 4]);
        let plan = &self.layers.plan;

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
            let mut p = self.layers.plan[index].parent;
            while let Some(pi) = p {
                if scratch.eligible[pi] || self.isolates(pi) {
                    depth += 1;
                }
                p = self.layers.plan[pi].parent;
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

        let mut pages = Vec::new();
        for depth in (0..active_depths).rev() {
            if depth == 0 {
                if scratch.by_depth[0].is_empty() && !has_cohort {
                    continue;
                }
                if let Some(reused) =
                    self.try_reuse_depth0_pages(&scratch.by_depth[0], atlas_max_dim)
                {
                    for rp in reused {
                        self.finalize_depth_page(
                            rp,
                            atlas_max_dim,
                            &mut scratch.red_inputs,
                            &mut pages,
                        );
                    }
                    continue;
                }
                for page in self.pack_depth0_with_cohort(&scratch.by_depth[0], atlas_max_dim) {
                    self.finalize_depth_page(
                        page,
                        atlas_max_dim,
                        &mut scratch.red_inputs,
                        &mut pages,
                    );
                }
                continue;
            }
            if scratch.by_depth[depth].is_empty() {
                continue;
            }
            let inputs: Vec<PackInput> = scratch.by_depth[depth]
                .iter()
                .map(|&(li, r)| PackInput {
                    layer_index: li,
                    width: r[2] as u32,
                    height: r[3] as u32,
                })
                .collect();
            for mut page in pack_depth_pages(&inputs, depth as u16, atlas_max_dim) {
                for tile in &mut page.tiles {
                    let r = scratch.rects[tile.layer_index];
                    tile.capture_rect = r;
                    tile.sub_offset = [0, 0];
                    tile.sub_size = [r[2] as u32, r[3] as u32];
                }
                self.finalize_depth_page(
                    page,
                    atlas_max_dim,
                    &mut scratch.red_inputs,
                    &mut pages,
                );
            }
        }
        self.layers.blur_atlas.scratch = scratch;
        BlurAtlasPlan { pages }
    }

    /// Validates that `Disposition::BlurAtlas` layer `index` has valid, format/fade-matched atlas,
    /// scratch-pool, composite, and pipeline state on the `can_keep_unchanged_layers` fast path.
    pub(crate) fn can_keep_blur_atlas_layer(&self, index: usize) -> bool {
        let layers = &self.layers;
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
            crate::damaged::f32_bits(self.fade_stops[0]),
            crate::damaged::f32_bits(self.fade_stops[1]),
        ];
        if page.format != layer_fmt
            || !page.capture_valid
            || page.rendered_fade_stops != fade_stops
            || page.composite_binding != layers.bindings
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