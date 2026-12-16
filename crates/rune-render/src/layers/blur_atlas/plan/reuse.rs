//! Pooled [`PackedPage`] recycling, `O(C log C)` depth-0 cohort layout reuse, and scratch-backed
//! Frame-1 depth-0 cohort packing.

use crate::Renderer;
use crate::layers::plan::rect_of;

use super::super::pack::{
    area_u64, bucket_dim, pack_depth_pages_into, padded_tile_area, within_shrink_budget,
};
use super::super::{
    BlurAtlasPlan, BlurAtlasScratch, BlurCohortSlot, CohortSlotPlacement, PackInput, PackedPage,
    PackedTile,
};
use super::{rect_contains, rect_to_i32};

/// Maximum recycled [`PackedPage`] shells retained in [`BlurAtlasScratch::plan_pages_pool`] so
/// one-off multi-page bursts do not pin excess CPU heap between frames.
pub(in super::super) const MAX_POOLED_PLAN_PAGES: usize = 16;

/// Read-only view of one candidate depth-0 atlas page's cohort layout and physical texture bounds.
#[derive(Clone, Copy)]
pub(in super::super) struct Depth0PageView<'a> {
    pub(in super::super) active_size: [u32; 2],
    pub(in super::super) tex_size: [u32; 2],
    pub(in super::super) cohort_layout: &'a [CohortSlotPlacement],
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
    for _ in 0..page_count {
        pages.push(scratch.take_page());
    }
    scratch.page_slot_offsets.clear();
    scratch.page_slot_offsets.reserve(page_count);
    let mut total_slots = 0usize;
    for pi in 0..page_count {
        scratch.page_slot_offsets.push(total_slots);
        total_slots += page_at(pi).cohort_layout.len();
    }
    scratch.flat_matched.clear();
    scratch.flat_matched.resize(total_slots, false);

    for &(layer_index, r) in active {
        let mut best: Option<(usize, usize, i64)> = None;
        for pi in 0..page_count {
            let off = scratch.page_slot_offsets[pi];
            let layout = page_at(pi).cohort_layout;
            for (si, slot) in layout.iter().enumerate() {
                if scratch.flat_matched[off + si] || !rect_contains(slot.rect, r) {
                    continue;
                }
                let slack = i64::from(slot.rect[2] - r[2]) + i64::from(slot.rect[3] - r[3]);
                if best.is_none_or(|(_, _, bs)| slack < bs) {
                    best = Some((pi, si, slack));
                }
            }
        }
        let Some((pi, si, _)) = best else {
            recycle_tail(pages, base, &mut scratch.plan_pages_pool);
            return false;
        };
        let off = scratch.page_slot_offsets[pi];
        scratch.flat_matched[off + si] = true;
        let slot = page_at(pi).cohort_layout[si];
        pages[base + pi].tiles.push(PackedTile {
            layer_index,
            atlas_pos: slot.atlas_pos,
            size: slot.size,
            capture_rect: slot.rect,
            sub_offset: [(r[0] - slot.rect[0]) as u32, (r[1] - slot.rect[1]) as u32],
            sub_size: [r[2] as u32, r[3] as u32],
        });
    }

    // Index `cohort` by `(node_id, ci)` so every placed slot matches its equal-`node_id` subslice
    // in `O(log C)` while preserving exact first-page/first-slot matching and first-`ci` lookup.
    scratch.cohort_by_node.clear();
    scratch.cohort_by_node.reserve(cohort.len());
    for (ci, cs) in cohort.iter().enumerate() {
        scratch.cohort_by_node.push((cs.node_id, ci));
    }
    scratch.cohort_by_node.sort_unstable();

    scratch.flat_matched.clear();
    scratch.flat_matched.resize(cohort.len(), false);
    scratch.per_page_reserved.clear();
    scratch.per_page_reserved.resize(page_count, 0);
    scratch.per_page_live.clear();
    scratch.per_page_live.resize(page_count, 0);

    let mut matched_cohort = 0usize;
    for pi in 0..page_count {
        for placed in page_at(pi).cohort_layout {
            let start = scratch
                .cohort_by_node
                .partition_point(|&(nid, _)| nid < placed.node_id);
            let mut k = start;
            while k < scratch.cohort_by_node.len()
                && scratch.cohort_by_node[k].0 == placed.node_id
            {
                let ci = scratch.cohort_by_node[k].1;
                if !scratch.flat_matched[ci] && rect_contains(placed.rect, cohort[ci].rect) {
                    scratch.flat_matched[ci] = true;
                    matched_cohort += 1;
                    scratch.per_page_reserved[pi] = scratch.per_page_reserved[pi]
                        .saturating_add(padded_tile_area(placed.size));
                    scratch.per_page_live[pi] += 1;
                }
                k += 1;
            }
        }
    }
    if matched_cohort != cohort.len() {
        recycle_tail(pages, base, &mut scratch.plan_pages_pool);
        return false;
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

        // 1. Cohort-backed stable layout reuse across 1..N depth-0 pages (including delayed-only pages).
        let cohort = &self.layers.blur_atlas.cohort;
        if !cohort.is_empty()
            && scratch
                .depth0_page_indices
                .iter()
                .all(|&idx| !active_pages[idx].cohort_layout.is_empty())
        {
            let indices = std::mem::take(&mut scratch.depth0_page_indices);
            let ok = try_reuse_depth0_cohort(
                indices.len(),
                |pi| {
                    let p = &active_pages[indices[pi]];
                    Depth0PageView {
                        active_size: p.active_size,
                        tex_size: [p.texture.width(), p.texture.height()],
                        cohort_layout: &p.cohort_layout,
                    }
                },
                active,
                cohort,
                atlas_max_dim,
                scratch,
                pages,
            );
            scratch.depth0_page_indices = indices;
            return ok;
        }

        // 2. Non-cohort sub-rect capture reuse (e.g. static or direct-prepared blur shrinking σ).
        if scratch.depth0_page_indices.len() == 1 {
            let prev = &active_pages[scratch.depth0_page_indices[0]];
            let have_tex = [prev.texture.width(), prev.texture.height()];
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
