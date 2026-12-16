//! Pooled [`PackedPage`] recycling, `O(C log C)` depth-0 cohort layout reuse, and scratch-backed
//! Frame-1 depth-0 cohort packing.

use crate::Renderer;
use crate::layers::plan::rect_of;

use super::super::pack::{
    area_u64, bucket_dim, pack_depth_pages_into, padded_tile_area, within_shrink_budget,
};
use super::super::{
    BlurAtlasPlan, BlurAtlasScratch, BlurCohortSlot, CapturedTileRecord, CohortSlotPlacement,
    PackInput, PackedPage, PackedTile,
};
use super::bvh::{PlacedSlot, query_slot_bvh, rebuild_slot_bvh, remove_bvh_leaf};
use super::{rect_contains, rect_to_i32};

/// Maximum recycled [`PackedPage`] shells retained in [`BlurAtlasScratch::plan_pages_pool`] so
/// one-off multi-page bursts do not pin excess CPU heap between frames.
pub(in super::super) const MAX_POOLED_PLAN_PAGES: usize = 16;

/// Read-only view of one candidate depth-0 atlas page's cohort layout, captured tiles, and
/// physical texture bounds.
#[derive(Clone, Copy)]
pub(in super::super) struct Depth0PageView<'a> {
    pub(in super::super) active_size: [u32; 2],
    pub(in super::super) tex_size: [u32; 2],
    pub(in super::super) cohort_layout: &'a [CohortSlotPlacement],
    pub(in super::super) occupied_tiles: &'a [CapturedTileRecord],
}

#[inline]
pub(super) fn recycle_page_into(pool: &mut Vec<PackedPage>, mut page: PackedPage) {
    if pool.len() < MAX_POOLED_PLAN_PAGES {
        page.clear_for_reuse();
        pool.push(page);
    }
}

pub(super) fn recycle_tail(
    pages: &mut Vec<PackedPage>,
    base: usize,
    pool: &mut Vec<PackedPage>,
) {
    while pages.len() > base {
        if let Some(page) = pages.pop() {
            recycle_page_into(pool, page);
        }
    }
}

pub(super) fn retain_non_empty_pages(
    pages: &mut Vec<PackedPage>,
    base: usize,
    pool: &mut Vec<PackedPage>,
) {
    let mut i = base;
    while i < pages.len() {
        if pages[i].tiles.is_empty() && pages[i].cohort_slots.is_empty() {
            let page = pages.remove(i);
            recycle_page_into(pool, page);
        } else {
            i += 1;
        }
    }
}

impl BlurAtlasScratch {
    #[inline]
    pub(super) fn take_page(&mut self) -> PackedPage {
        let mut page = self.plan_pages_pool.pop().unwrap_or_default();
        page.clear_for_reuse();
        page
    }

    #[inline]
    pub(in super::super) fn recycle_page(&mut self, page: PackedPage) {
        recycle_page_into(&mut self.plan_pages_pool, page);
    }

    /// Takes the recycled outer `Vec<PackedPage>` for a new frame plan, returning any leftover
    /// entries to [`Self::plan_pages_pool`] first.
    #[inline]
    pub(in super::super) fn take_plan_vec(&mut self) -> Vec<PackedPage> {
        let mut pages = std::mem::take(&mut self.recycled_plan_vec);
        for page in pages.drain(..) {
            recycle_page_into(&mut self.plan_pages_pool, page);
        }
        pages
    }

    /// Returns a finished frame plan's [`PackedPage`] shells (capped at [`MAX_POOLED_PLAN_PAGES`])
    /// and outer vector capacity back to scratch for the next frame.
    pub(in super::super) fn recycle_plan(&mut self, mut plan: BlurAtlasPlan) {
        for page in plan.pages.drain(..) {
            recycle_page_into(&mut self.plan_pages_pool, page);
        }
        self.recycled_plan_vec = plan.pages;
    }
}

/// Attempts cohort-backed stable layout reuse across `page_count` depth-0 pages using `O(C log C)`
/// sorted `(node_id, cohort_idx)` lookups and pooled scratch buffers. On any mismatch or `1.25×`
/// shrink-budget breach, recycles speculative pages back to `scratch.plan_pages_pool` and returns
/// `false` (fail-closed).
pub(in super::super) fn try_reuse_depth0_cohort<'a>(
    page_count: usize,
    page_at: impl Fn(usize) -> Depth0PageView<'a>,
    active: &[(usize, [i32; 4])],
    cohort: &[BlurCohortSlot],
    atlas_max_dim: u32,
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) -> bool {
    let base = pages.len();
    let total_slots: usize = (0..page_count).map(|pi| page_at(pi).cohort_layout.len()).sum();
    if active.len() > total_slots {
        return false;
    }
    for _ in 0..page_count {
        pages.push(scratch.take_page());
    }

    // Active layers carry only geometric rects (no `node_id`), so index all placed slots once in
    // the scratch-pooled containment BVH keyed by `(w + h, flat_index)` for exact min-slack,
    // earliest-`(pi, si)` matching without an `O(A * C)` scan.
    if !active.is_empty() {
        scratch.placed_slots.clear();
        scratch.placed_slots.reserve(total_slots);
        let mut flat = 0u32;
        for pi in 0..page_count {
            for (si, slot) in page_at(pi).cohort_layout.iter().enumerate() {
                let span = i64::from(slot.rect[2]) + i64::from(slot.rect[3]);
                scratch.placed_slots.push(PlacedSlot::from_rect(slot.rect, span, flat, pi as u32, si as u32));
                flat += 1;
            }
        }
        rebuild_slot_bvh(&mut scratch.placed_slots, &mut scratch.slot_bvh);
        for &(layer_index, r) in active {
            let Some(leaf_idx) = query_slot_bvh(&scratch.slot_bvh, r) else {
                recycle_tail(pages, base, &mut scratch.plan_pages_pool);
                return false;
            };
            let entry = scratch.placed_slots[scratch.slot_bvh[leaf_idx as usize].right as usize];
            remove_bvh_leaf(&mut scratch.slot_bvh, leaf_idx);
            let pi = entry.page as usize;
            let slot = page_at(pi).cohort_layout[entry.slot as usize];
            pages[base + pi].tiles.push(PackedTile {
                layer_index,
                atlas_pos: slot.atlas_pos,
                size: slot.size,
                capture_rect: slot.rect,
                sub_offset: [(r[0] - slot.rect[0]) as u32, (r[1] - slot.rect[1]) as u32],
                sub_size: [r[2] as u32, r[3] as u32],
            });
        }
    }

    // Index `cohort` by `(node_id, ci)` and placed slots by `(node_id, page_pos, slot_idx)` so
    // every cohort entry resolves its earliest `(page_pos, slot_idx)` containing slot via sorted
    // merge (using `slot_bvh` keyed by run rank when duplicate `node_id`s appear on both sides to
    // avoid `O(k^2)` rescanning).
    scratch.cohort_by_node.clear();
    scratch.cohort_by_node.reserve(cohort.len());
    for (ci, cs) in cohort.iter().enumerate() {
        scratch.cohort_by_node.push((cs.node_id, ci));
    }
    scratch.cohort_by_node.sort_unstable();

    scratch.placed_by_node.clear();
    scratch.placed_by_node.reserve(total_slots);
    for pi in 0..page_count {
        for (si, placed) in page_at(pi).cohort_layout.iter().enumerate() {
            scratch.placed_by_node.push((placed.node_id, pi as u32, si as u32));
        }
    }
    scratch.placed_by_node.sort_unstable();

    scratch.per_page_reserved.clear();
    scratch.per_page_reserved.resize(page_count, 0);
    scratch.per_page_live.clear();
    scratch.per_page_live.resize(page_count, 0);

    let (mut c_start, mut p_start) = (0usize, 0usize);
    while c_start < scratch.cohort_by_node.len() {
        let nid = scratch.cohort_by_node[c_start].0;
        let mut c_end = c_start + 1;
        while c_end < scratch.cohort_by_node.len() && scratch.cohort_by_node[c_end].0 == nid {
            c_end += 1;
        }
        p_start += scratch.placed_by_node[p_start..].partition_point(|&(pn, _, _)| pn < nid);
        if p_start == scratch.placed_by_node.len() || scratch.placed_by_node[p_start].0 != nid {
            recycle_tail(pages, base, &mut scratch.plan_pages_pool);
            return false;
        }
        let mut p_end = p_start + 1;
        while p_end < scratch.placed_by_node.len() && scratch.placed_by_node[p_end].0 == nid {
            p_end += 1;
        }
        let (c_len, p_len) = (c_end - c_start, p_end - p_start);
        if p_len == 1 {
            let (_, pi_u, si_u) = scratch.placed_by_node[p_start];
            let pi = pi_u as usize;
            let placed = page_at(pi).cohort_layout[si_u as usize];
            if scratch.cohort_by_node[c_start..c_end]
                .iter()
                .any(|&(_, ci)| !rect_contains(placed.rect, cohort[ci].rect))
            {
                recycle_tail(pages, base, &mut scratch.plan_pages_pool);
                return false;
            }
            let add_area = padded_tile_area(placed.size).saturating_mul(c_len as u64);
            scratch.per_page_reserved[pi] = scratch.per_page_reserved[pi].saturating_add(add_area);
            scratch.per_page_live[pi] += c_len;
        } else if c_len == 1 {
            let cs = cohort[scratch.cohort_by_node[c_start].1];
            let Some(&(_, pi_u, si_u)) = scratch.placed_by_node[p_start..p_end].iter().find(|&&(_, pi_u, si_u)| {
                rect_contains(page_at(pi_u as usize).cohort_layout[si_u as usize].rect, cs.rect)
            }) else {
                recycle_tail(pages, base, &mut scratch.plan_pages_pool);
                return false;
            };
            let pi = pi_u as usize;
            let placed = page_at(pi).cohort_layout[si_u as usize];
            scratch.per_page_reserved[pi] =
                scratch.per_page_reserved[pi].saturating_add(padded_tile_area(placed.size));
            scratch.per_page_live[pi] += 1;
        } else {
            scratch.placed_slots.clear();
            scratch.placed_slots.reserve(p_len);
            for (rank, &(_, pi_u, si_u)) in scratch.placed_by_node[p_start..p_end].iter().enumerate() {
                let placed = page_at(pi_u as usize).cohort_layout[si_u as usize];
                scratch.placed_slots.push(PlacedSlot::from_rect(placed.rect, 0, rank as u32, pi_u, si_u));
            }
            rebuild_slot_bvh(&mut scratch.placed_slots, &mut scratch.slot_bvh);
            for &(_, ci) in &scratch.cohort_by_node[c_start..c_end] {
                let Some(leaf_idx) = query_slot_bvh(&scratch.slot_bvh, cohort[ci].rect) else {
                    recycle_tail(pages, base, &mut scratch.plan_pages_pool);
                    return false;
                };
                let entry = scratch.placed_slots[scratch.slot_bvh[leaf_idx as usize].right as usize];
                let pi = entry.page as usize;
                let placed = page_at(pi).cohort_layout[entry.slot as usize];
                scratch.per_page_reserved[pi] =
                    scratch.per_page_reserved[pi].saturating_add(padded_tile_area(placed.size));
                scratch.per_page_live[pi] += 1;
            }
        }
        (c_start, p_start) = (c_end, p_end);
    }

    // Enforce strict 1.25× bound directly against actual `reserved_padded_area` on every page
    // (allowing exact-unchanged single-tile bucket floor so a 1-tile cohort never thrashes).
    for pi in 0..page_count {
        let view = page_at(pi);
        let have_tex = view.tex_size;
        if have_tex[0] > atlas_max_dim || have_tex[1] > atlas_max_dim {
            recycle_tail(pages, base, &mut scratch.plan_pages_pool);
            return false;
        }
        let reserved = scratch.per_page_reserved[pi];
        let unchanged_cohort =
            scratch.per_page_live[pi] == view.cohort_layout.len() && have_tex == view.active_size;
        if !unchanged_cohort
            && area_u64(have_tex).saturating_mul(4) > reserved.saturating_mul(5)
        {
            recycle_tail(pages, base, &mut scratch.plan_pages_pool);
            return false;
        }
        if pages[base + pi].tiles.is_empty() && scratch.per_page_live[pi] == 0 {
            continue;
        }
        let dst = &mut pages[base + pi];
        dst.tiles.sort_unstable_by_key(|t| t.layer_index);
        dst.cohort_slots.clear();
        dst.cohort_slots.reserve(view.cohort_layout.len());
        for &placed in view.cohort_layout {
            let start = scratch
                .cohort_by_node
                .partition_point(|&(nid, _)| nid < placed.node_id);
            let needs_direct_scratch = scratch
                .cohort_by_node
                .get(start)
                .is_some_and(|&(nid, ci)| {
                    nid == placed.node_id && cohort[ci].needs_direct_scratch
                });
            dst.cohort_slots
                .push(CohortSlotPlacement { needs_direct_scratch, ..placed });
        }
        dst.depth = 0;
        dst.size = view.active_size;
        dst.reserved_padded_area = reserved;
    }
    retain_non_empty_pages(pages, base, &mut scratch.plan_pages_pool);
    pages.len() > base
}

/// Packs depth-0 active tiles together with all viewport-visible delayed cohort reservations
/// (preserving delayed-only pages) into `pages` using pooled scratch buffers.
pub(in super::super) fn pack_depth0_with_cohort_into(
    active: &[(usize, [i32; 4])],
    cohort: &[BlurCohortSlot],
    n_plan: usize,
    atlas_max_dim: u32,
    rect_for_layer: impl Fn(usize) -> [i32; 4],
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) {
    let base = pages.len();
    if cohort.is_empty() {
        scratch.pack_inputs.clear();
        scratch.pack_inputs.extend(active.iter().map(|&(li, r)| PackInput {
            layer_index: li,
            width: r[2] as u32,
            height: r[3] as u32,
        }));
        pack_depth_pages_into(
            &scratch.pack_inputs,
            0,
            atlas_max_dim,
            &mut scratch.pack_sort,
            &mut scratch.pack_keep,
            &mut scratch.plan_pages_pool,
            pages,
        );
        for page in &mut pages[base..] {
            for tile in &mut page.tiles {
                let r = rect_for_layer(tile.layer_index);
                tile.capture_rect = r;
                tile.sub_offset = [0, 0];
                tile.sub_size = [r[2] as u32, r[3] as u32];
            }
        }
        return;
    }

    scratch.flat_matched.clear();
    scratch.flat_matched.resize(cohort.len(), false);
    scratch.pack_inputs.clear();
    scratch.pack_inputs.reserve(active.len() + cohort.len());
    scratch.active_meta.clear();
    scratch.active_meta.reserve(active.len());

    for &(li, r) in active {
        let mut best: Option<(usize, i64)> = None;
        for (ci, cs) in cohort.iter().enumerate() {
            if scratch.flat_matched[ci] || !rect_contains(cs.rect, r) {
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
            scratch.flat_matched[ci] = true;
            let cs = cohort[ci];
            scratch.pack_inputs.push(PackInput {
                layer_index: li,
                width: cs.rect[2] as u32,
                height: cs.rect[3] as u32,
            });
            scratch.active_meta.push((
                li,
                cs.rect,
                r,
                Some((cs.node_id, cs.needs_direct_scratch)),
            ));
        } else {
            scratch.pack_inputs.push(PackInput {
                layer_index: li,
                width: r[2] as u32,
                height: r[3] as u32,
            });
            scratch.active_meta.push((li, r, r, None));
        }
    }
    for (ci, cs) in cohort.iter().enumerate() {
        if scratch.flat_matched[ci] {
            continue;
        }
        let cw = cs.rect[2] as u32;
        let ch = cs.rect[3] as u32;
        if cw > 0 && ch > 0 && cw <= atlas_max_dim && ch <= atlas_max_dim {
            scratch.pack_inputs.push(PackInput {
                layer_index: n_plan + ci,
                width: cw,
                height: ch,
            });
        }
    }

    if !scratch.active_meta.windows(2).all(|w| w[0].0 < w[1].0) {
        scratch.active_meta.sort_unstable_by_key(|m| m.0);
    }

    pack_depth_pages_into(
        &scratch.pack_inputs,
        0,
        atlas_max_dim,
        &mut scratch.pack_sort,
        &mut scratch.pack_keep,
        &mut scratch.plan_pages_pool,
        pages,
    );
    for page in &mut pages[base..] {
        page.cohort_slots.clear();
        page.cohort_slots.reserve(page.tiles.len());
        let mut write = 0usize;
        for read in 0..page.tiles.len() {
            let t = page.tiles[read];
            if t.layer_index < n_plan {
                let meta_idx = scratch
                    .active_meta
                    .binary_search_by_key(&t.layer_index, |m| m.0)
                    .expect("packed active layer must exist in active_meta");
                let (_, cap_rect, sub_rect, node_id) = scratch.active_meta[meta_idx];
                if let Some((nid, needs_direct_scratch)) = node_id {
                    page.cohort_slots.push(CohortSlotPlacement {
                        node_id: nid,
                        rect: cap_rect,
                        atlas_pos: t.atlas_pos,
                        size: t.size,
                        needs_direct_scratch,
                    });
                }
                page.tiles[write] = PackedTile {
                    layer_index: t.layer_index,
                    atlas_pos: t.atlas_pos,
                    size: t.size,
                    capture_rect: cap_rect,
                    sub_offset: [
                        (sub_rect[0] - cap_rect[0]) as u32,
                        (sub_rect[1] - cap_rect[1]) as u32,
                    ],
                    sub_size: [sub_rect[2] as u32, sub_rect[3] as u32],
                };
                write += 1;
            } else {
                let cs = cohort[t.layer_index - n_plan];
                page.cohort_slots.push(CohortSlotPlacement {
                    node_id: cs.node_id,
                    rect: cs.rect,
                    atlas_pos: t.atlas_pos,
                    size: t.size,
                    needs_direct_scratch: cs.needs_direct_scratch,
                });
            }
        }
        page.tiles.truncate(write);
        page.tiles.sort_unstable_by_key(|t| t.layer_index);
    }
    // Preserve delayed-only cohort pages so Frame 1 pre-allocates every cohort page once.
    retain_non_empty_pages(pages, base, &mut scratch.plan_pages_pool);
}

/// Pure depth-0 reuse dispatcher covering cohort-backed stable layouts (failing closed whenever a
/// non-empty cohort is requested and any candidate page lacks cohort metadata) and single-page
/// non-cohort sub-rect capture reuse.
pub(in super::super) fn try_reuse_depth0_pages_into<'a>(
    page_count: usize,
    page_at: impl Fn(usize) -> Depth0PageView<'a>,
    active: &[(usize, [i32; 4])],
    cohort: &[BlurCohortSlot],
    atlas_max_dim: u32,
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) -> bool {
    if page_count == 0 {
        return false;
    }
    // 1. Cohort-backed stable layout reuse across 1..N depth-0 pages (including delayed-only pages).
    // Fail closed when a non-empty cohort is requested and any previous page lacks cohort metadata,
    // forcing repacking instead of falling through to non-cohort reuse.
    if !cohort.is_empty() {
        if (0..page_count).any(|pi| page_at(pi).cohort_layout.is_empty()) {
            return false;
        }
        return try_reuse_depth0_cohort(
            page_count,
            page_at,
            active,
            cohort,
            atlas_max_dim,
            scratch,
            pages,
        );
    }

    // 2. Non-cohort sub-rect capture reuse (e.g. static or direct-prepared blur shrinking σ).
    if page_count == 1 {
        let prev = page_at(0);
        let have_tex = prev.tex_size;
        if have_tex[0] <= atlas_max_dim
            && have_tex[1] <= atlas_max_dim
            && prev.occupied_tiles.len() == active.len()
            && !prev.occupied_tiles.is_empty()
        {
            scratch.flat_matched.clear();
            scratch.flat_matched.resize(prev.occupied_tiles.len(), false);
            let mut page = scratch.take_page();
            page.tiles.reserve(active.len());
            let mut active_padded_area = 0u64;
            let mut tight_w = 0u32;
            let mut tight_h = 0u32;
            let mut all_matched = true;
            for &(layer_index, r) in active {
                let mut best: Option<(usize, i64)> = None;
                for (oi, occ) in prev.occupied_tiles.iter().enumerate() {
                    if scratch.flat_matched[oi] || !rect_contains(occ.captured_rect, r) {
                        continue;
                    }
                    let slack = i64::from(occ.captured_rect[2] - r[2])
                        + i64::from(occ.captured_rect[3] - r[3]);
                    if best.is_none_or(|(_, bs)| slack < bs) {
                        best = Some((oi, slack));
                    }
                }
                let Some((oi, _)) = best else {
                    all_matched = false;
                    break;
                };
                scratch.flat_matched[oi] = true;
                let occ = prev.occupied_tiles[oi];
                let sub_size = [r[2] as u32, r[3] as u32];
                active_padded_area =
                    active_padded_area.saturating_add(padded_tile_area(sub_size));
                tight_w = tight_w.max(sub_size[0]);
                tight_h = tight_h.max(sub_size[1]);
                page.tiles.push(PackedTile {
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
            if all_matched {
                let min_need = [
                    bucket_dim(tight_w, atlas_max_dim),
                    bucket_dim(tight_h, atlas_max_dim),
                ];
                if within_shrink_budget(have_tex, min_need, active_padded_area, atlas_max_dim) {
                    page.tiles.sort_unstable_by_key(|t| t.layer_index);
                    page.depth = 0;
                    page.size = prev.active_size;
                    page.reserved_padded_area = active_padded_area;
                    pages.push(page);
                    return true;
                }
            }
            scratch.recycle_page(page);
        }
    }
    false
}

impl Renderer {
    /// Attempts to reuse existing depth-0 cohort or captured-tile page layout(s) so pure scale /
    /// opacity / shrinking-σ frames and waking staggered cohort tiles never repack or re-capture
    /// existing tiles, while shrinking immediately whenever actual `reserved_padded_area` drops
    /// past `1.25×` of physical texture area.
    pub(super) fn try_reuse_depth0_pages(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
        scratch: &mut BlurAtlasScratch,
        pages: &mut Vec<PackedPage>,
    ) -> bool {
        let layer_fmt = self.layer_format();
        let active_pages = self.layers.blur_atlas.active_pages();
        scratch.depth0_page_indices.clear();
        for (idx, p) in active_pages.iter().enumerate() {
            if p.depth == 0 && p.format == layer_fmt && p.capture_valid {
                scratch.depth0_page_indices.push(idx);
            }
        }
        if scratch.depth0_page_indices.is_empty() {
            return false;
        }
        let indices = std::mem::take(&mut scratch.depth0_page_indices);
        let ok = try_reuse_depth0_pages_into(
            indices.len(),
            |pi| {
                let p = &active_pages[indices[pi]];
                Depth0PageView {
                    active_size: p.active_size,
                    tex_size: [p.texture.width(), p.texture.height()],
                    cohort_layout: &p.cohort_layout,
                    occupied_tiles: &p.occupied_tiles,
                }
            },
            active,
            &self.layers.blur_atlas.cohort,
            atlas_max_dim,
            scratch,
            pages,
        );
        scratch.depth0_page_indices = indices;
        ok
    }

    /// Packs depth-0 active tiles together with ALL viewport-visible delayed cohort reservations
    /// (preserving delayed-only pages too!) so Frame 1 allocates the full cohort once with zero
    /// mid-entrance reallocations.
    pub(super) fn pack_depth0_with_cohort(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
        scratch: &mut BlurAtlasScratch,
        pages: &mut Vec<PackedPage>,
    ) {
        let plan = &self.layers.plan;
        pack_depth0_with_cohort_into(
            active,
            &self.layers.blur_atlas.cohort,
            plan.len(),
            atlas_max_dim,
            |li| rect_to_i32(rect_of(plan[li].edges)),
            scratch,
            pages,
        );
    }
}
