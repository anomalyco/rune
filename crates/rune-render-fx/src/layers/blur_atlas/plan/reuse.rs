//! Pooled [`PackedPage`] recycling, `O(C log C)` depth-0 cohort layout reuse, and scratch-backed
//! Frame-1 depth-0 cohort packing.

use crate::layers::LayersFxSlotExt as _;
use crate::layers::plan::rect_of;

use super::super::pack::{
    area_u64, bucket_dim, pack_depth_pages_into, padded_tile_area, within_shrink_budget,
};
use super::super::{
    BlurAtlasPlan, BlurAtlasScratch, BlurCohortSlot, CapturedTileRecord, CohortSlotPlacement,
    PackInput, PackedPage, PackedTile,
};
use super::{rect_contains, rect_to_i32};

/// Maximum recycled [`PackedPage`] shells retained in [`BlurAtlasScratch::plan_pages_pool`] so
/// one-off multi-page bursts do not pin excess CPU heap between frames.
pub(in super::super) const MAX_POOLED_PLAN_PAGES: usize = 16;

/// Maximum contiguous equal-`node_id` run length allowed in depth-0 cohort reuse and packing;
/// longer runs fail closed to active-only packing so duplicate-ID handling stays `O(C log C)`.
pub(in super::super) const MAX_DUPLICATE_NODE_ID_RUN: usize = 16;

/// Maximum primary-axis overlapping slots scanned per active layer during depth-0 cohort reuse or
/// packing; denser overlaps fail closed to active-only packing so matching stays `O((A + C) log C)`.
pub(in super::super) const MAX_ACTIVE_SLOT_SCAN: usize = 64;

#[cfg(test)]
thread_local! {
    static SLOT_TREE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in super::super) fn take_slot_tree_scans() -> usize {
    SLOT_TREE_SCANS.with(|c| c.replace(0))
}

#[inline]
fn has_oversized_node_id_run<T>(sorted: &[T], key: impl Fn(&T) -> u64) -> bool {
    sorted
        .windows(MAX_DUPLICATE_NODE_ID_RUN + 1)
        .any(|w| key(&w[0]) == key(&w[MAX_DUPLICATE_NODE_ID_RUN]))
}

/// Populates and sorts `out` with `(node_id, cohort_idx)` and returns `false` if any contiguous
/// equal-`node_id` run exceeds [`MAX_DUPLICATE_NODE_ID_RUN`].
fn index_cohort_by_node(cohort: &[BlurCohortSlot], out: &mut Vec<(u64, usize)>) -> bool {
    out.clear();
    out.reserve(cohort.len());
    for (ci, cs) in cohort.iter().enumerate() {
        out.push((cs.node_id, ci));
    }
    rune_core::sort::small_sort_unstable_by(out, |a, b| a < b);
    !has_oversized_node_id_run(out.as_slice(), |&(nid, _)| nid)
}

enum SlotQuery {
    Match(usize, u32, u32),
    None,
    Overflow,
}

/// Re-sorts non-empty `scratch.placed_by_node` along the sparser spatial axis, builds a pooled
/// max-end segment tree in `scratch.slot_max_end`, and clears `scratch.flat_matched`.
fn build_slot_tree(
    scratch: &mut BlurAtlasScratch,
    rect_of_entry: &impl Fn(u32, u32) -> [i32; 4],
) -> (usize, usize) {
    let n = scratch.placed_by_node.len();
    debug_assert!(n > 0);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    let (mut sum_w, mut sum_h) = (0u128, 0u128);
    for &(_, a, b) in &scratch.placed_by_node {
        let r = rect_of_entry(a, b);
        let ex = r[0].saturating_add(r[2]);
        let ey = r[1].saturating_add(r[3]);
        min_x = min_x.min(r[0]);
        max_x = max_x.max(ex);
        min_y = min_y.min(r[1]);
        max_y = max_y.max(ey);
        sum_w = sum_w.saturating_add((i64::from(ex) - i64::from(r[0])).max(0) as u128);
        sum_h = sum_h.saturating_add((i64::from(ey) - i64::from(r[1])).max(0) as u128);
    }
    let span_x = (i64::from(max_x) - i64::from(min_x)).max(1) as u128;
    let span_y = (i64::from(max_y) - i64::from(min_y)).max(1) as u128;
    let axis = usize::from(sum_w.saturating_mul(span_y) > sum_h.saturating_mul(span_x));
    let other = 1 - axis;
    rune_core::sort::small_sort_unstable_by(
        &mut scratch.placed_by_node,
        |&(_, aa, ab), &(_, ba, bb)| {
            let ra = rect_of_entry(aa, ab);
            let rb = rect_of_entry(ba, bb);
            (ra[axis], ra[other], aa, ab) < (rb[axis], rb[other], ba, bb)
        },
    );
    let cap = n.next_power_of_two();
    scratch.slot_max_end.clear();
    scratch.slot_max_end.resize(cap * 2, i32::MIN);
    for (i, &(_, a, b)) in scratch.placed_by_node.iter().enumerate() {
        let r = rect_of_entry(a, b);
        scratch.slot_max_end[cap + i] = r[axis].saturating_add(r[axis + 2]);
    }
    for i in (1..cap).rev() {
        scratch.slot_max_end[i] =
            scratch.slot_max_end[i * 2].max(scratch.slot_max_end[i * 2 + 1]);
    }
    scratch.flat_matched.clear();
    scratch.flat_matched.resize(n, false);
    (axis, cap)
}

/// Finds the earliest-`(a, b)` unused slot containing `r` with minimum `(width + height)` span via
/// `partition_point` + the pooled max-end segment tree, returning [`SlotQuery::Overflow`] once
/// more than [`MAX_ACTIVE_SLOT_SCAN`] primary-axis overlapping leaves are visited.
fn query_slot_tree(
    scratch: &BlurAtlasScratch,
    axis: usize,
    cap: usize,
    r: [i32; 4],
    rect_of_entry: &impl Fn(u32, u32) -> [i32; 4],
) -> SlotQuery {
    let rp0 = r[axis];
    let rp1 = rp0.saturating_add(r[axis + 2]);
    let hi = scratch
        .placed_by_node
        .partition_point(|&(_, a, b)| rect_of_entry(a, b)[axis] <= rp0);
    let mut best: Option<(usize, i64, u32, u32)> = None;
    let mut scanned = 0usize;
    let mut stack = [(0usize, 0usize, 0usize); 64];
    stack[0] = (1, 0, cap);
    let mut sp = usize::from(hi > 0 && scratch.slot_max_end[1] >= rp1);
    while sp > 0 {
        sp -= 1;
        let (node, l, r_end) = stack[sp];
        if r_end - l == 1 {
            scanned += 1;
            #[cfg(test)]
            SLOT_TREE_SCANS.with(|c| c.set(c.get() + 1));
            if scanned > MAX_ACTIVE_SLOT_SCAN {
                return SlotQuery::Overflow;
            }
            if !scratch.flat_matched[l] {
                let (_, a, b) = scratch.placed_by_node[l];
                let sr = rect_of_entry(a, b);
                if rect_contains(sr, r) {
                    let span = i64::from(sr[2]) + i64::from(sr[3]);
                    if best.is_none_or(|(_, bs, ba, bb)| (span, a, b) < (bs, ba, bb)) {
                        best = Some((l, span, a, b));
                    }
                }
            }
            continue;
        }
        let mid = l.midpoint(r_end);
        if mid < hi && scratch.slot_max_end[node * 2 + 1] >= rp1 {
            stack[sp] = (node * 2 + 1, mid, r_end);
            sp += 1;
        }
        if scratch.slot_max_end[node * 2] >= rp1 {
            stack[sp] = (node * 2, l, mid);
            sp += 1;
        }
    }
    match best {
        Some((pos, _, a, b)) => SlotQuery::Match(pos, a, b),
        None => SlotQuery::None,
    }
}

/// Matches each active layer rect to the earliest-`(page, slot)` unused placed slot with minimum
/// `(width + height)` span, failing closed if any active rect has no containing slot or overflows
/// [`MAX_ACTIVE_SLOT_SCAN`] (`O(C log C)` worst-case since `active.len() <= total_slots`).
fn match_active_slots<'a>(
    active: &[(usize, [i32; 4])],
    page_at: &impl Fn(usize) -> Depth0PageView<'a>,
    scratch: &mut BlurAtlasScratch,
    pages: &mut [PackedPage],
) -> bool {
    let slot_rect = |pi_u: u32, si_u: u32| page_at(pi_u as usize).cohort_layout[si_u as usize].rect;
    let (axis, cap) = build_slot_tree(scratch, &slot_rect);
    for &(layer_index, r) in active {
        let SlotQuery::Match(pos, pi_u, si_u) = query_slot_tree(scratch, axis, cap, r, &slot_rect)
        else {
            return false;
        };
        scratch.flat_matched[pos] = true;
        let pi = pi_u as usize;
        let slot = page_at(pi).cohort_layout[si_u as usize];
        pages[pi].tiles.push(PackedTile {
            layer_index,
            atlas_pos: slot.atlas_pos,
            size: slot.size,
            capture_rect: slot.rect,
            sub_offset: [(r[0] - slot.rect[0]) as u32, (r[1] - slot.rect[1]) as u32],
            sub_size: [r[2] as u32, r[3] as u32],
        });
    }
    true
}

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

/// Attempts cohort-backed stable layout reuse across `page_count` depth-0 pages in strict worst-case
/// `O(C log C)` time using pooled scratch buffers. Fails closed (recycling any speculative pages
/// back to `scratch.plan_pages_pool` and returning `false`) on any mismatch, `1.25×` shrink-budget
/// breach, equal-`node_id` run longer than [`MAX_DUPLICATE_NODE_ID_RUN`], or active-layer overlap
/// exceeding [`MAX_ACTIVE_SLOT_SCAN`].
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

    // Index `cohort` by `(node_id, ci)` and placed slots by `(node_id, page_pos, slot_idx)`.
    // Real frames carry unique `node_id`s; fail closed immediately if either side has a contiguous
    // duplicate run longer than `MAX_DUPLICATE_NODE_ID_RUN` so every remaining run scan is `O(1)`.
    if !index_cohort_by_node(cohort, &mut scratch.cohort_by_node) {
        return false;
    }

    scratch.placed_by_node.clear();
    scratch.placed_by_node.reserve(total_slots);
    for pi in 0..page_count {
        for (si, placed) in page_at(pi).cohort_layout.iter().enumerate() {
            scratch.placed_by_node.push((placed.node_id, pi as u32, si as u32));
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut scratch.placed_by_node, |a, b| a < b);
    if has_oversized_node_id_run(&scratch.placed_by_node, |&(nid, _, _)| nid) {
        return false;
    }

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
            return false;
        }
        let mut p_end = p_start + 1;
        while p_end < scratch.placed_by_node.len() && scratch.placed_by_node[p_end].0 == nid {
            p_end += 1;
        }
        debug_assert!(c_end - c_start <= MAX_DUPLICATE_NODE_ID_RUN);
        debug_assert!(p_end - p_start <= MAX_DUPLICATE_NODE_ID_RUN);
        for &(_, ci) in &scratch.cohort_by_node[c_start..c_end] {
            let cs_rect = cohort[ci].rect;
            let Some(&(_, pi_u, si_u)) = scratch.placed_by_node[p_start..p_end]
                .iter()
                .find(|&&(_, pi_u, si_u)| {
                    rect_contains(
                        page_at(pi_u as usize).cohort_layout[si_u as usize].rect,
                        cs_rect,
                    )
                })
            else {
                return false;
            };
            let pi = pi_u as usize;
            let placed = page_at(pi).cohort_layout[si_u as usize];
            scratch.per_page_reserved[pi] =
                scratch.per_page_reserved[pi].saturating_add(padded_tile_area(placed.size));
            scratch.per_page_live[pi] += 1;
        }
        (c_start, p_start) = (c_end, p_end);
    }

    // Enforce strict 1.25× bound directly against actual `reserved_padded_area` on every page
    // (allowing exact-unchanged single-tile bucket floor so a 1-tile cohort never thrashes).
    for pi in 0..page_count {
        let view = page_at(pi);
        let have_tex = view.tex_size;
        if have_tex[0] > atlas_max_dim || have_tex[1] > atlas_max_dim {
            return false;
        }
        let reserved = scratch.per_page_reserved[pi];
        let unchanged_cohort =
            scratch.per_page_live[pi] == view.cohort_layout.len() && have_tex == view.active_size;
        if !unchanged_cohort
            && area_u64(have_tex).saturating_mul(4) > reserved.saturating_mul(5)
        {
            return false;
        }
    }

    for _ in 0..page_count {
        pages.push(scratch.take_page());
    }
    if !active.is_empty() && !match_active_slots(active, &page_at, scratch, &mut pages[base..]) {
        recycle_tail(pages, base, &mut scratch.plan_pages_pool);
        return false;
    }

    for pi in 0..page_count {
        if pages[base + pi].tiles.is_empty() && scratch.per_page_live[pi] == 0 {
            continue;
        }
        let view = page_at(pi);
        let dst = &mut pages[base + pi];
        rune_core::sort::small_sort_unstable_by(&mut dst.tiles, |a, b| {
            a.layer_index < b.layer_index
        });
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
        dst.reserved_padded_area = scratch.per_page_reserved[pi];
    }
    retain_non_empty_pages(pages, base, &mut scratch.plan_pages_pool);
    pages.len() > base
}

fn pack_depth0_active_only(
    active: &[(usize, [i32; 4])],
    atlas_max_dim: u32,
    rect_for_layer: &impl Fn(usize) -> [i32; 4],
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) {
    let base = pages.len();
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
}

/// Packs depth-0 active tiles together with all viewport-visible delayed cohort reservations
/// (preserving delayed-only pages) in `O((A + C) log C)` using pooled scratch buffers. Fails
/// closed to active-only packing (skipping cohort reservations) when any equal-`node_id` run
/// exceeds [`MAX_DUPLICATE_NODE_ID_RUN`] or any active layer overflows [`MAX_ACTIVE_SLOT_SCAN`].
pub(in super::super) fn pack_depth0_with_cohort_into(
    active: &[(usize, [i32; 4])],
    cohort: &[BlurCohortSlot],
    n_plan: usize,
    atlas_max_dim: u32,
    rect_for_layer: impl Fn(usize) -> [i32; 4],
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) {
    if cohort.is_empty() || !index_cohort_by_node(cohort, &mut scratch.cohort_by_node) {
        pack_depth0_active_only(active, atlas_max_dim, &rect_for_layer, scratch, pages);
        return;
    }
    scratch.placed_by_node.clear();
    scratch.placed_by_node.reserve(cohort.len());
    for (ci, cs) in cohort.iter().enumerate() {
        if cs.rect[2] > 0
            && cs.rect[3] > 0
            && (cs.rect[2] as u32) <= atlas_max_dim
            && (cs.rect[3] as u32) <= atlas_max_dim
        {
            scratch.placed_by_node.push((0, ci as u32, 0));
        }
    }
    if scratch.placed_by_node.is_empty() {
        pack_depth0_active_only(active, atlas_max_dim, &rect_for_layer, scratch, pages);
        return;
    }

    let base = pages.len();
    scratch.pack_inputs.clear();
    scratch.pack_inputs.reserve(active.len() + scratch.placed_by_node.len());
    scratch.active_meta.clear();
    scratch.active_meta.reserve(active.len());

    if !active.is_empty() {
        let cohort_rect = |ci_u: u32, _: u32| cohort[ci_u as usize].rect;
        let (axis, cap) = build_slot_tree(scratch, &cohort_rect);
        for &(li, r) in active {
            match query_slot_tree(scratch, axis, cap, r, &cohort_rect) {
                SlotQuery::Match(pos, ci_u, _) => {
                    scratch.flat_matched[pos] = true;
                    let cs = cohort[ci_u as usize];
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
                }
                SlotQuery::None => {
                    scratch.pack_inputs.push(PackInput {
                        layer_index: li,
                        width: r[2] as u32,
                        height: r[3] as u32,
                    });
                    scratch.active_meta.push((li, r, r, None));
                }
                SlotQuery::Overflow => {
                    pack_depth0_active_only(active, atlas_max_dim, &rect_for_layer, scratch, pages);
                    return;
                }
            }
        }
    } else {
        scratch.flat_matched.clear();
        scratch.flat_matched.resize(scratch.placed_by_node.len(), false);
    }
    for (pos, &(_, ci_u, _)) in scratch.placed_by_node.iter().enumerate() {
        if !scratch.flat_matched[pos] {
            let ci = ci_u as usize;
            let cs = cohort[ci];
            scratch.pack_inputs.push(PackInput {
                layer_index: n_plan + ci,
                width: cs.rect[2] as u32,
                height: cs.rect[3] as u32,
            });
        }
    }

    if !scratch.active_meta.windows(2).all(|w| w[0].0 < w[1].0) {
        rune_core::sort::small_sort_unstable_by(&mut scratch.active_meta, |a, b| a.0 < b.0);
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
        rune_core::sort::small_sort_unstable_by(&mut page.tiles, |a, b| {
            a.layer_index < b.layer_index
        });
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
                    rune_core::sort::small_sort_unstable_by(&mut page.tiles, |a, b| {
                        a.layer_index < b.layer_index
                    });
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

impl LayersBlurAtlasPlanReuseSuperFxExt for crate::Renderer {
    /// Attempts to reuse existing depth-0 cohort or captured-tile page layout(s) so pure scale /
    /// opacity / shrinking-σ frames and waking staggered cohort tiles never repack or re-capture
    /// existing tiles, while shrinking immediately whenever actual `reserved_padded_area` drops
    /// past `1.25×` of physical texture area.
    fn try_reuse_depth0_pages(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
        scratch: &mut BlurAtlasScratch,
        pages: &mut Vec<PackedPage>,
    ) -> bool {
        let layer_fmt = self.layer_format();
        let Some(fx) = self.layers.fx.layers_ref() else { return false };
        let active_pages = fx.blur_atlas.active_pages();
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
            &self.layers.blur_cohort,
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
    fn pack_depth0_with_cohort(
        &self,
        active: &[(usize, [i32; 4])],
        atlas_max_dim: u32,
        scratch: &mut BlurAtlasScratch,
        pages: &mut Vec<PackedPage>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let plan = &fx.plan;
        pack_depth0_with_cohort_into(
            active,
            &self.layers.blur_cohort,
            plan.len(),
            atlas_max_dim,
            |li| rect_to_i32(rect_of(plan[li].edges)),
            scratch,
            pages,
        );
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(super) trait LayersBlurAtlasPlanReuseSuperFxExt {
    fn try_reuse_depth0_pages(&self, p0: &[(usize, [i32; 4])], p1: u32, p2: &mut BlurAtlasScratch, p3: &mut Vec<PackedPage>) -> bool;
    fn pack_depth0_with_cohort(&self, p0: &[(usize, [i32; 4])], p1: u32, p2: &mut BlurAtlasScratch, p3: &mut Vec<PackedPage>);
}
