//! Single-page non-cohort depth-0 blur-atlas capture reuse with `O(N)` positional exact matching
//! and `O(N log N)` segment-tree matching (via [`build_slot_tree`] and [`query_slot_tree`]) for
//! pages larger than [`SLOT_TREE_THRESHOLD`].

use super::super::rect_contains;
use super::super::super::pack::{bucket_dim, padded_tile_area, within_shrink_budget};
use super::super::super::{BlurAtlasScratch, CapturedTileRecord, PackedPage, PackedTile};
use super::{Depth0PageView, SlotQuery, build_slot_tree, query_slot_tree};

/// Tile-count cutoff above which non-positional non-cohort matching builds the pooled slot segment
/// tree instead of scanning `occupied_tiles` linearly.
const SLOT_TREE_THRESHOLD: usize = 8;

#[derive(Default)]
struct ReusedBounds {
    active_padded_area: u64,
    tight_w: u32,
    tight_h: u32,
}

impl ReusedBounds {
    #[inline]
    fn push(
        &mut self,
        page: &mut PackedPage,
        layer_index: usize,
        occ: CapturedTileRecord,
        r: [i32; 4],
    ) {
        let sub_size = [r[2] as u32, r[3] as u32];
        self.active_padded_area =
            self.active_padded_area.saturating_add(padded_tile_area(sub_size));
        self.tight_w = self.tight_w.max(sub_size[0]);
        self.tight_h = self.tight_h.max(sub_size[1]);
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
}

#[inline]
fn rect_slack(outer: [i32; 4], inner: [i32; 4]) -> i64 {
    i64::from(outer[2]) - i64::from(inner[2]) + (i64::from(outer[3]) - i64::from(inner[3]))
}

fn find_best_linear(
    flat_matched: &[bool],
    r: [i32; 4],
    occupied: &[CapturedTileRecord],
) -> Option<usize> {
    let mut best: Option<(usize, i64)> = None;
    for (oi, occ) in occupied.iter().enumerate() {
        if flat_matched[oi] || !rect_contains(occ.captured_rect, r) {
            continue;
        }
        let slack = rect_slack(occ.captured_rect, r);
        if best.is_none_or(|(_, bs)| slack < bs) {
            best = Some((oi, slack));
            if slack == 0 {
                break;
            }
        }
    }
    best.map(|(oi, _)| oi)
}

fn find_best_placed_linear(
    scratch: &BlurAtlasScratch,
    axis: usize,
    r: [i32; 4],
    occupied: &[CapturedTileRecord],
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize, i64)> = None;
    for (pos, &(_, oi_u, _)) in scratch.placed_by_node.iter().enumerate() {
        let oi = oi_u as usize;
        let sr = occupied[oi].captured_rect;
        if sr[axis] > r[axis] {
            break;
        }
        if scratch.flat_matched[pos] || !rect_contains(sr, r) {
            continue;
        }
        let slack = rect_slack(sr, r);
        if best.is_none_or(|(_, boi, bs)| (slack, oi) < (bs, boi)) {
            best = Some((pos, oi, slack));
            // `placed_by_node` is sorted by `(sr[axis], sr[1 - axis], oi, 0)`, and every
            // non-saturating `slack == 0` containing rect equals `r`, so the first hit has the
            // smallest original `oi`.
            if slack == 0 {
                break;
            }
        }
    }
    best.map(|(pos, oi, _)| (pos, oi))
}

fn match_with_slot_tree(
    occupied: &[CapturedTileRecord],
    active: &[(usize, [i32; 4])],
    scratch: &mut BlurAtlasScratch,
    page: &mut PackedPage,
    bounds: &mut ReusedBounds,
) -> bool {
    scratch.placed_by_node.clear();
    scratch.placed_by_node.extend((0..occupied.len()).map(|oi| (0, oi as u32, 0)));
    let occ_rect = |oi_u: u32, _: u32| occupied[oi_u as usize].captured_rect;
    let (axis, cap) = build_slot_tree(scratch, &occ_rect);
    for &(layer_index, r) in active {
        let (pos, oi) = match query_slot_tree(scratch, axis, cap, r, &occ_rect) {
            SlotQuery::Match(pos, oi_u, _) => (pos, oi_u as usize),
            SlotQuery::None => return false,
            SlotQuery::Overflow => {
                let Some(found) = find_best_placed_linear(scratch, axis, r, occupied) else {
                    return false;
                };
                found
            }
        };
        scratch.flat_matched[pos] = true;
        bounds.push(page, layer_index, occupied[oi], r);
    }
    true
}

/// Attempts single-page non-cohort sub-rect capture reuse (for example, static frames or
/// direct-prepared blurs with shrinking `σ`).
///
/// Preserves exact greedy `(slack, oi)` assignment and strict `1.25×` shrink-budget enforcement
/// for non-saturating `[i32; 4]` rects, recycling the pooled page on any mismatch or shrink-budget
/// failure.
pub(super) fn try_reuse_non_cohort_page(
    prev: Depth0PageView<'_>,
    active: &[(usize, [i32; 4])],
    atlas_max_dim: u32,
    scratch: &mut BlurAtlasScratch,
    pages: &mut Vec<PackedPage>,
) -> bool {
    let have_tex = prev.tex_size;
    let occupied = prev.occupied_tiles;
    if have_tex[0] > atlas_max_dim
        || have_tex[1] > atlas_max_dim
        || occupied.len() != active.len()
        || occupied.is_empty()
    {
        return false;
    }

    let mut page = scratch.take_page();
    page.tiles.reserve(active.len());
    let mut bounds = ReusedBounds::default();

    let matched = if occupied.iter().zip(active).all(|(occ, &(_, r))| occ.captured_rect == r) {
        for (&occ, &(layer_index, r)) in occupied.iter().zip(active) {
            bounds.push(&mut page, layer_index, occ, r);
        }
        true
    } else if occupied.len() <= SLOT_TREE_THRESHOLD {
        scratch.flat_matched.clear();
        scratch.flat_matched.resize(occupied.len(), false);
        let mut all_matched = true;
        for &(layer_index, r) in active {
            let Some(oi) = find_best_linear(&scratch.flat_matched, r, occupied) else {
                all_matched = false;
                break;
            };
            scratch.flat_matched[oi] = true;
            bounds.push(&mut page, layer_index, occupied[oi], r);
        }
        all_matched
    } else {
        match_with_slot_tree(occupied, active, scratch, &mut page, &mut bounds)
    };

    if !matched {
        scratch.recycle_page(page);
        return false;
    }
    let min_need =
        [bucket_dim(bounds.tight_w, atlas_max_dim), bucket_dim(bounds.tight_h, atlas_max_dim)];
    if !within_shrink_budget(have_tex, min_need, bounds.active_padded_area, atlas_max_dim) {
        scratch.recycle_page(page);
        return false;
    }
    // Use strict `<` so equal `layer_index` inputs still run `small_sort_unstable_by` (matching
    // prior heapsort behavior when `len > 20`), while skipping unique strictly-ascending frames.
    if !page.tiles.windows(2).all(|w| w[0].layer_index < w[1].layer_index) {
        rune_core::sort::small_sort_unstable_by(&mut page.tiles, |a, b| {
            a.layer_index < b.layer_index
        });
    }
    page.depth = 0;
    page.size = prev.active_size;
    page.reserved_padded_area = bounds.active_padded_area;
    pages.push(page);
    true
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_ACTIVE_SLOT_SCAN, take_slot_tree_scans, try_reuse_depth0_pages_into};
    use super::*;

    fn occ(oi: usize, rect: [i32; 4]) -> CapturedTileRecord {
        CapturedTileRecord {
            atlas_pos: [oi as u32, 0],
            size: [rect[2] as u32, rect[3] as u32],
            captured_rect: rect,
            capture_sig: (oi as u64, 1),
            image_mask: 0,
        }
    }

    fn tight_tex(active: &[(usize, [i32; 4])]) -> [u32; 2] {
        let mut w = 0u32;
        let mut h = 0u32;
        for &(_, r) in active {
            w = w.max(r[2] as u32);
            h = h.max(r[3] as u32);
        }
        [bucket_dim(w, 8192), bucket_dim(h, 8192)]
    }

    fn view<'a>(
        active_size: [u32; 2],
        tex_size: [u32; 2],
        occupied_tiles: &'a [CapturedTileRecord],
    ) -> Depth0PageView<'a> {
        Depth0PageView { active_size, tex_size, cohort_layout: &[], occupied_tiles }
    }

    #[test]
    fn positional_fast_path_skips_slot_tree_and_flat_matched() {
        let occupied: Vec<_> = (0..12).map(|i| occ(i, [i as i32 * 100, 0, 64, 64])).collect();
        let active: Vec<_> = (0..12).map(|i| (i * 2, occupied[i].captured_rect)).collect();
        let mut scratch = BlurAtlasScratch::default();
        scratch.flat_matched = vec![true, false, true];
        let mut pages = Vec::new();
        let v = view([250, 190], [256, 192], &occupied);
        take_slot_tree_scans();
        let ok =
            try_reuse_depth0_pages_into(1, |_| v, &active, &[], 8192, &mut scratch, &mut pages);
        assert!(ok);
        assert_eq!(scratch.flat_matched, [true, false, true]);
        assert_eq!(take_slot_tree_scans(), 0);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].depth, 0);
        assert_eq!(pages[0].size, [250, 190]);
        assert_eq!(pages[0].reserved_padded_area, 12 * padded_tile_area([64, 64]));
        for (i, tile) in pages[0].tiles.iter().enumerate() {
            assert_eq!(tile.layer_index, i * 2);
            assert_eq!(tile.atlas_pos, [i as u32, 0]);
            assert_eq!(tile.sub_offset, [0, 0]);
            assert_eq!(tile.sub_size, [64, 64]);
        }

        // Exact positional rect match with descending `layer_index` still sorts output tiles.
        let active_desc: Vec<_> = (0..12).map(|i| (11 - i, occupied[i].captured_rect)).collect();
        pages.clear();
        assert!(try_reuse_non_cohort_page(v, &active_desc, 8192, &mut scratch, &mut pages));
        assert_eq!(scratch.flat_matched, [true, false, true]);
        assert_eq!(take_slot_tree_scans(), 0);
        for (k, tile) in pages[0].tiles.iter().enumerate() {
            assert_eq!(tile.layer_index, k);
            assert_eq!(tile.atlas_pos, [(11 - k) as u32, 0]);
        }
    }

    #[test]
    fn slot_tree_and_linear_break_equal_slack_ties_by_earliest_oi() {
        let mut occupied: Vec<_> = (0..12).map(|i| occ(i, [i as i32 * 200, 800, 50, 50])).collect();
        occupied[0] = occ(0, [0, 0, 50, 50]);
        occupied[1] = occ(1, [200, 0, 50, 50]);
        occupied[2] = occ(2, [10, 400, 100, 100]);
        occupied[10] = occ(10, [0, 400, 100, 100]);
        occupied[3] = occ(3, [0, 600, 60, 80]);
        occupied[11] = occ(11, [0, 600, 80, 60]);
        let mut active = vec![
            (0, [10, 400, 50, 50]),
            (1, [0, 400, 50, 50]),
            (2, [0, 600, 50, 50]),
            (3, [20, 600, 50, 50]),
            (4, [0, 0, 50, 50]),
            (5, [200, 0, 50, 50]),
        ];
        for i in 4..10 {
            active.push((i + 2, [i as i32 * 200, 800, 50, 50]));
        }
        let tex = tight_tex(&active);
        let mut scratch = BlurAtlasScratch::default();
        let mut pages = Vec::new();
        take_slot_tree_scans();
        let v = view(tex, tex, &occupied);
        assert!(try_reuse_non_cohort_page(v, &active, 8192, &mut scratch, &mut pages));
        assert!(take_slot_tree_scans() > 0);
        assert_eq!(pages[0].tiles[0].atlas_pos[0], 2);
        assert_eq!(pages[0].tiles[1].atlas_pos[0], 10);
        assert_eq!(pages[0].tiles[2].atlas_pos[0], 3);
        assert_eq!(pages[0].tiles[3].atlas_pos[0], 11);
        assert_eq!(pages[0].tiles[3].sub_offset, [20, 0]);
        assert_eq!(pages[0].tiles[4].atlas_pos[0], 0);
        assert_eq!(pages[0].tiles[5].atlas_pos[0], 1);

        // `N == SLOT_TREE_THRESHOLD` stays on the linear path without querying the slot tree.
        let mut small_occ: Vec<_> =
            (0..SLOT_TREE_THRESHOLD).map(|i| occ(i, [i as i32 * 100, 0, 50, 50])).collect();
        small_occ[0] = occ(0, [0, 0, 60, 60]);
        small_occ[1] = occ(1, [0, 0, 60, 60]);
        let mut small_act: Vec<_> =
            small_occ.iter().enumerate().map(|(i, o)| (i, o.captured_rect)).collect();
        small_act[0].1 = [5, 5, 50, 50];
        let small_tex = tight_tex(&small_act);
        pages.clear();
        let sv = view(small_tex, small_tex, &small_occ);
        assert!(try_reuse_non_cohort_page(sv, &small_act, 8192, &mut scratch, &mut pages));
        assert_eq!(take_slot_tree_scans(), 0);
        assert_eq!(pages[0].tiles[0].atlas_pos[0], 0);
        assert_eq!(pages[0].tiles[0].sub_offset, [5, 5]);
        assert_eq!(pages[0].tiles[1].atlas_pos[0], 1);
    }

    #[test]
    fn duplicate_rects_and_unsorted_active_preserve_greedy_order() {
        let big = [0, 0, 80, 80];
        let small = [200, 0, 40, 40];
        let occupied = [
            occ(0, big),
            occ(1, small),
            occ(2, small),
            occ(3, big),
            occ(4, small),
            occ(5, small),
            occ(6, big),
            occ(7, small),
            occ(8, small),
            occ(9, big),
        ];
        let active = [
            (50, [0, 0, 40, 40]),
            (10, [10, 10, 40, 40]),
            (40, big),
            (20, big),
            (35, small),
            (5, [200, 0, 30, 30]),
            (25, small),
            (15, small),
            (45, small),
            (30, small),
        ];
        let tex = tight_tex(&active);
        let mut scratch = BlurAtlasScratch::default();
        let mut pages = Vec::new();
        let v = view(tex, tex, &occupied);
        assert!(try_reuse_non_cohort_page(v, &active, 8192, &mut scratch, &mut pages));
        let got: Vec<_> = pages[0].tiles.iter().map(|t| (t.layer_index, t.atlas_pos[0])).collect();
        assert_eq!(
            got,
            [
                (5, 2), (10, 3), (15, 5), (20, 9), (25, 4),
                (30, 8), (35, 1), (40, 6), (45, 7), (50, 0),
            ],
        );
    }

    #[test]
    fn overflow_fallback_matches_earliest_oi_and_slack_zero() {
        let n = MAX_ACTIVE_SLOT_SCAN + 8;
        let mut occupied: Vec<_> = (0..n).map(|i| occ(i, [0, 0, 200, 200])).collect();
        occupied[68] = occ(68, [50, 50, 80, 80]);
        occupied[3] = occ(3, [90, 90, 80, 80]);
        occupied[66] = occ(66, [100, 100, 10, 10]);
        occupied[70] = occ(70, [100, 100, 10, 10]);
        let mut active: Vec<_> = (0..4).map(|i| (i, [100, 100, 10, 10])).collect();
        active.extend((4..n).map(|i| (i, [0, 0, 200, 200])));
        let tex = tight_tex(&active);
        let mut scratch = BlurAtlasScratch::default();
        let mut pages = Vec::new();
        take_slot_tree_scans();
        let v = view(tex, tex, &occupied);
        assert!(try_reuse_non_cohort_page(v, &active, 8192, &mut scratch, &mut pages));
        assert!(take_slot_tree_scans() > MAX_ACTIVE_SLOT_SCAN);
        assert_eq!(pages[0].tiles.len(), n);
        assert_eq!(pages[0].tiles[0].atlas_pos[0], 66);
        assert_eq!(pages[0].tiles[1].atlas_pos[0], 70);
        assert_eq!(pages[0].tiles[2].atlas_pos[0], 3);
        assert_eq!(pages[0].tiles[3].atlas_pos[0], 68);
        assert_eq!(pages[0].tiles[4].atlas_pos[0], 0);
        assert_eq!(pages[0].tiles[7].atlas_pos[0], 4);
    }

    fn assert_fail(
        v: Depth0PageView<'_>,
        act: &[(usize, [i32; 4])],
        max_dim: u32,
        scratch: &mut BlurAtlasScratch,
        pages: &mut Vec<PackedPage>,
        pool_before: usize,
    ) {
        assert!(!try_reuse_non_cohort_page(v, act, max_dim, scratch, pages));
        assert_eq!(scratch.plan_pages_pool.len(), pool_before);
        assert!(pages.is_empty());
    }

    #[test]
    fn shrink_budget_and_mismatch_recycle_page() {
        let mut scratch = BlurAtlasScratch::default();
        scratch.recycle_page(PackedPage::default());
        let pb = scratch.plan_pages_pool.len();
        let mut pages = Vec::new();
        let (s, p) = (&mut scratch, &mut pages);

        let one = [occ(0, [0, 0, 10, 10])];
        let one_act = [(0, [0, 0, 10, 10])];
        assert_fail(view([64, 64], [64, 64], &[]), &[], 8192, s, p, pb);
        assert_fail(view([64, 64], [64, 64], &one), &[], 8192, s, p, pb);
        assert_fail(view([128, 64], [128, 64], &one), &one_act, 64, s, p, pb);
        // Positional exact match failing the 1.25× shrink budget recycles its page.
        assert_fail(view([256, 256], [256, 256], &one), &one_act, 8192, s, p, pb);

        // Linear mismatch (`N <= 8`).
        let two = [occ(0, [0, 0, 50, 50]), occ(1, [0, 0, 50, 50])];
        let two_act = [(0, [0, 0, 50, 50]), (1, [0, 0, 60, 60])];
        assert_fail(view([64, 64], [64, 64], &two), &two_act, 8192, s, p, pb);

        // Slot-tree `None` mismatch (`N > 8`).
        let ten: Vec<_> = (0..10).map(|i| occ(i, [0, 0, 50, 50])).collect();
        let mut ten_act: Vec<_> = (0..10).map(|i| (i, [0, 0, 50, 50])).collect();
        ten_act[9].1 = [500, 500, 10, 10];
        assert_fail(view([64, 64], [64, 64], &ten), &ten_act, 8192, s, p, pb);

        // Slot-tree `Overflow` fallback returning `None` (`N > 64`).
        let n = MAX_ACTIVE_SLOT_SCAN + 8;
        let wide: Vec<_> = (0..n).map(|i| occ(i, [0, 0, 200, 10])).collect();
        let miss: Vec<_> = (0..n).map(|i| (i, [0, 50, 10, 10])).collect();
        assert_fail(view([64, 64], [64, 64], &wide), &miss, 8192, s, p, pb);

        // Multi-page non-cohort input is rejected by the dispatcher.
        let v = view([64, 64], [64, 64], &one);
        let multi =
            try_reuse_depth0_pages_into(2, |_| v, &one_act, &[], 8192, &mut scratch, &mut pages);
        assert!(!multi);
        assert!(pages.is_empty());
    }
}
