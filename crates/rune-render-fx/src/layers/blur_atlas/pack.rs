//! Pure shelf packer for batched blur-atlas pages and reduced-resolution work layouts.
//!
//! Packs every eligible blurred layer (including `N = 1`, nested depths, and Frame-1 presence
//! cohorts with delayed reservations) into tightly bucketed pages with a 1 px transparent gutter
//! between neighbours. Physical atlas slack is strictly capped at `1.25×` of the active/reserved
//! padded area and shrinks as soon as padded area drops past `1.25×`.

use std::ops::DerefMut;

use rune_alloc::SmallVec;

/// Transparent pixel gutter separating adjacent packed tiles inside an atlas page.
pub const GUTTER: u32 = 1;

/// Inline scratch capacity for standalone [`pack_depth_pages`] and [`pack_reduced_layout`] calls.
const INLINE_PACK_SCRATCH: usize = 16;

/// Atlas texture dimension rounding step (matches `layers::plan::BUCKET`).
pub const ATLAS_BUCKET: u32 = 64;

pub use rune_paint::BlurCohortSlot;

/// Persistent placement of one cohort reservation inside a depth-0 atlas page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CohortSlotPlacement {
    pub node_id: u64,
    pub rect: [i32; 4],
    pub atlas_pos: [u32; 2],
    pub size: [u32; 2],
    pub needs_direct_scratch: bool,
}

/// One eligible blurred layer submitted to the shelf packer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackInput {
    pub layer_index: usize,
    pub width: u32,
    pub height: u32,
}

/// One packed tile slot inside a [`PackedPage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedTile {
    pub layer_index: usize,
    pub atlas_pos: [u32; 2],
    pub size: [u32; 2],
    /// Full captured rect `[x, y, w, h]` in resting device pixels (matches `size`).
    pub capture_rect: [i32; 4],
    /// Offset `[dx, dy]` inside `capture_rect` where this frame's active blur rect starts.
    pub sub_offset: [u32; 2],
    /// Active blur rect dimensions (`<= size`) for this frame's sigma.
    pub sub_size: [u32; 2],
}

/// One packed blur-atlas page at nesting `depth` with bucketed dimensions and tiles sorted by
/// `layer_index` ascending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedPage {
    pub depth: u16,
    pub size: [u32; 2],
    /// Sum of padded `(w + GUTTER) * (h + GUTTER)` areas across all active + cohort-reserved tiles.
    pub reserved_padded_area: u64,
    pub tiles: Vec<PackedTile>,
    /// Cohort placements for depth-0 pages when Frame-1 cohort pre-sizing is active.
    pub cohort_slots: Vec<CohortSlotPlacement>,
    /// Exact bounding extent `[w, h]` of Direct tiles (`1.33 < sigma <= 3.0`) on this page, or
    /// `None` when no tile on this page runs Direct passes.
    pub direct_extent: Option<[u32; 2]>,
    /// Shared `ScratchPool::primary` reservation for a cohort page whose waiting/delayed tiles
    /// still carry `sigma > SMALL_SIGMA_MAX` while active tiles on this frame are Small-tier.
    pub cohort_direct_reserve: Option<[u32; 2]>,
    /// Packed reduced-resolution tiles `(tile_slot_idx, [rx, ry], [red_w, red_h])` for Reduced
    /// tiles (`sigma > 3.0`) on this page, and their bucketed extent.
    pub reduced_tiles: Vec<(usize, [u32; 2], [u32; 2])>,
    pub reduced_extent: Option<[u32; 2]>,
}

impl PackedPage {
    /// Clears all per-frame vectors and metadata while retaining inner allocations for reuse.
    #[inline]
    pub(super) fn clear_for_reuse(&mut self) {
        self.depth = 0;
        self.size = [0, 0];
        self.reserved_padded_area = 0;
        self.tiles.clear();
        self.cohort_slots.clear();
        self.direct_extent = None;
        self.cohort_direct_reserve = None;
        self.reduced_tiles.clear();
        self.reduced_extent = None;
    }
}

/// Complete frame packing result across all blur nesting depths (ordered inner-depth first).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlurAtlasPlan {
    pub pages: Vec<PackedPage>,
}

impl BlurAtlasPlan {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    #[inline]
    pub fn total_tiles(&self) -> usize {
        self.pages.iter().map(|p| p.tiles.len()).sum()
    }

    /// Maximum `(primary_need, work_need)` across all planned pages for sizing `ScratchPool`.
    /// Small-σ-only frames return `(None, None)` (zero scratch textures allocated).
    pub fn scratch_needs(&self) -> (Option<[u32; 2]>, Option<[u32; 2]>) {
        let mut primary: Option<[u32; 2]> = None;
        let mut work: Option<[u32; 2]> = None;
        let grow = |acc: &mut Option<[u32; 2]>, sz: [u32; 2]| {
            *acc = Some(match *acc {
                Some(a) => [a[0].max(sz[0]), a[1].max(sz[1])],
                None => sz,
            });
        };
        for p in &self.pages {
            if let Some(d) = p.direct_extent.or(p.cohort_direct_reserve) {
                grow(&mut primary, d);
            }
            if let Some(r) = p.reduced_extent {
                grow(&mut primary, r);
                grow(&mut work, r);
            }
        }
        (primary, work)
    }
}

#[inline]
pub fn bucket_dim(px: u32, max_dim: u32) -> u32 {
    px.max(1)
        .div_ceil(ATLAS_BUCKET)
        .saturating_mul(ATLAS_BUCKET)
        .min(max_dim)
}

#[inline]
pub fn area_u64(size: [u32; 2]) -> u64 {
    u64::from(size[0]).saturating_mul(u64::from(size[1]))
}

#[inline]
pub fn padded_tile_area(size: [u32; 2]) -> u64 {
    u64::from(size[0].saturating_add(GUTTER))
        .saturating_mul(u64::from(size[1].saturating_add(GUTTER)))
}

#[derive(Default)]
struct ShelfCursor {
    x: u32,
    y: u32,
    h: u32,
    used_w: u32,
    used_h: u32,
}

impl ShelfCursor {
    #[inline]
    fn place(&mut self, item: PackInput, page_w: u32, max_dim: u32) -> Option<[u32; 2]> {
        if item.width > page_w || item.height > max_dim {
            return None;
        }
        let (ax, ay, next_x, next_y, next_h) = if self.x == 0 {
            if self.y.saturating_add(item.height) > max_dim {
                return None;
            }
            (0, self.y, item.width.saturating_add(GUTTER), self.y, item.height)
        } else if self.x.saturating_add(item.width) <= page_w
            && self.y.saturating_add(self.h.max(item.height)) <= max_dim
        {
            (
                self.x,
                self.y,
                self.x.saturating_add(item.width).saturating_add(GUTTER),
                self.y,
                self.h.max(item.height),
            )
        } else {
            let new_y = self.y.saturating_add(self.h).saturating_add(GUTTER);
            if new_y.saturating_add(item.height) > max_dim {
                return None;
            }
            (0, new_y, item.width.saturating_add(GUTTER), new_y, item.height)
        };

        self.used_w = self.used_w.max(ax.saturating_add(item.width));
        self.used_h = self.used_h.max(ay.saturating_add(item.height));
        self.x = next_x;
        self.y = next_y;
        self.h = next_h;
        Some([ax, ay])
    }
}

/// Pure scalar shelf simulation for one candidate page width with zero heap allocations.
pub(super) fn measure_one_page(rem: &[PackInput], page_w: u32, max_dim: u32) -> (usize, [u32; 2]) {
    let mut cursor = ShelfCursor::default();
    let mut placed = 0usize;
    for &item in rem {
        if cursor.place(item, page_w, max_dim).is_some() {
            placed += 1;
        }
    }
    let size = if placed == 0 {
        [0, 0]
    } else {
        [bucket_dim(cursor.used_w, max_dim), bucket_dim(cursor.used_h, max_dim)]
    };
    (placed, size)
}

trait PackBuf<T>: DerefMut<Target = [T]> {
    fn clear_buf(&mut self);
    fn push_buf(&mut self, value: T);
    fn extend_slice_buf(&mut self, slice: &[T])
    where
        T: Copy;
}

impl<T> PackBuf<T> for Vec<T> {
    #[inline]
    fn clear_buf(&mut self) {
        self.clear();
    }

    #[inline]
    fn push_buf(&mut self, value: T) {
        self.push(value);
    }

    #[inline]
    fn extend_slice_buf(&mut self, slice: &[T])
    where
        T: Copy,
    {
        self.extend_from_slice(slice);
    }
}

impl<T: Default + Copy, const N: usize> PackBuf<T> for SmallVec<T, N> {
    #[inline]
    fn clear_buf(&mut self) {
        self.clear();
    }

    #[inline]
    fn push_buf(&mut self, value: T) {
        self.push(value);
    }

    #[inline]
    fn extend_slice_buf(&mut self, slice: &[T])
    where
        T: Copy,
    {
        self.extend_from_slice(slice);
    }
}

fn emit_one_page_generic<T: PackBuf<PackedTile>, K: PackBuf<PackInput>>(
    rem: &[PackInput],
    page_w: u32,
    max_dim: u32,
    out_tiles: &mut T,
    out_keep: &mut K,
) -> [u32; 2] {
    out_tiles.clear_buf();
    out_keep.clear_buf();
    let mut cursor = ShelfCursor::default();
    for &item in rem {
        if let Some(atlas_pos) = cursor.place(item, page_w, max_dim) {
            out_tiles.push_buf(PackedTile {
                layer_index: item.layer_index,
                atlas_pos,
                size: [item.width, item.height],
                capture_rect: [0, 0, item.width as i32, item.height as i32],
                sub_offset: [0, 0],
                sub_size: [item.width, item.height],
            });
        } else {
            out_keep.push_buf(item);
        }
    }
    if out_tiles.is_empty() {
        [0, 0]
    } else {
        [bucket_dim(cursor.used_w, max_dim), bucket_dim(cursor.used_h, max_dim)]
    }
}

/// Materializes one shelf-packed page for the winning `page_w` into caller-supplied scratch
/// vectors, writing every unplaced item in order into `out_keep`.
#[cfg(test)]
#[inline]
pub(super) fn emit_one_page_into(
    rem: &[PackInput],
    page_w: u32,
    max_dim: u32,
    out_tiles: &mut Vec<PackedTile>,
    out_keep: &mut Vec<PackInput>,
) -> [u32; 2] {
    emit_one_page_generic(rem, page_w, max_dim, out_tiles, out_keep)
}

/// Returns `(best_width, placed_count)` across up to 12 deduplicated candidate widths using exact
/// `(placed DESC, bucketed_area ASC, first_candidate ASC)` tie-breaking with zero heap allocations.
fn best_page_width(rem: &[PackInput], max_dim: u32) -> Option<(u32, usize)> {
    if rem.is_empty() || max_dim == 0 {
        return None;
    }
    if rem.len() == 1 {
        let item = rem[0];
        if item.width > max_dim || item.height > max_dim {
            return None;
        }
        return Some((bucket_dim(item.width, max_dim), 1));
    }
    let mut max_w = 1u32;
    let mut total_area = 0u64;
    for &item in rem {
        max_w = max_w.max(item.width);
        total_area = total_area.saturating_add(padded_tile_area([item.width, item.height]));
    }
    let sqrt_w = (total_area as f64).sqrt().ceil().clamp(1.0, max_dim as f64) as u32;
    let step_w = max_w.saturating_add(GUTTER).max(1);
    let base_cols = (sqrt_w / step_w).max(1);

    let mut candidates = [0u32; 12];
    let mut cand_len = 0usize;
    let mut push_cand = |w: u32| {
        let clamped = bucket_dim(w.max(max_w), max_dim);
        if !candidates[..cand_len].contains(&clamped) && cand_len < candidates.len() {
            candidates[cand_len] = clamped;
            cand_len += 1;
        }
    };
    push_cand(sqrt_w);
    for delta in -3i32..=4i32 {
        let cols = base_cols.saturating_add_signed(delta).max(1);
        let raw = cols
            .saturating_mul(step_w)
            .saturating_sub(GUTTER)
            .min(max_dim);
        push_cand(raw);
    }
    push_cand(max_dim);

    let mut best: Option<(u32, usize, [u32; 2])> = None;
    for &cw in &candidates[..cand_len] {
        let (placed, size) = measure_one_page(rem, cw, max_dim);
        if placed == 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, best_len, best_size)) => {
                placed > best_len
                    || (placed == best_len && area_u64(size) < area_u64(best_size))
            }
        };
        if better {
            best = Some((cw, placed, size));
        }
    }
    best.map(|(cw, placed, _)| (cw, placed))
}

#[inline]
fn sort_pack_inputs(items: &mut [PackInput]) {
    rune_core::sort::small_sort_unstable_by(items, |a, b| {
        (b.height, b.width, a.layer_index) < (a.height, a.width, b.layer_index)
    });
}

fn pack_depth_pages_generic<B: PackBuf<PackInput>>(
    items: &[PackInput],
    depth: u16,
    max_dim: u32,
    scratch_rem: &mut B,
    scratch_keep: &mut B,
    page_pool: &mut Vec<PackedPage>,
    out_pages: &mut Vec<PackedPage>,
) {
    if items.is_empty() || max_dim == 0 {
        return;
    }
    scratch_rem.clear_buf();
    for &item in items {
        if item.width > 0 && item.height > 0 && item.width <= max_dim && item.height <= max_dim {
            scratch_rem.push_buf(item);
        }
    }
    if scratch_rem.is_empty() {
        return;
    }
    sort_pack_inputs(scratch_rem);

    while !scratch_rem.is_empty() {
        let Some((best_cw, best_placed)) = best_page_width(scratch_rem, max_dim) else {
            break;
        };
        let mut page = page_pool.pop().unwrap_or_default();
        page.clear_for_reuse();
        let size =
            emit_one_page_generic(scratch_rem, best_cw, max_dim, &mut page.tiles, scratch_keep);
        debug_assert_eq!(page.tiles.len(), best_placed);
        if page.tiles.is_empty() {
            break;
        }
        page.depth = depth;
        page.size = size;
        page.reserved_padded_area = page
            .tiles
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(padded_tile_area(t.size)));
        rune_core::sort::small_sort_unstable_by(&mut page.tiles, |a, b| {
            a.layer_index < b.layer_index
        });
        let done = page.tiles.len() == scratch_rem.len();
        out_pages.push(page);
        if done {
            break;
        }
        std::mem::swap(scratch_rem, scratch_keep);
    }
}

/// Scratch-backed variant of [`pack_depth_pages`] that reuses `scratch_rem`, `scratch_keep`, and
/// recycled [`PackedPage`] shells from `page_pool`, appending packed pages onto `out_pages`.
#[inline]
pub(super) fn pack_depth_pages_into(
    items: &[PackInput],
    depth: u16,
    max_dim: u32,
    scratch_rem: &mut Vec<PackInput>,
    scratch_keep: &mut Vec<PackInput>,
    page_pool: &mut Vec<PackedPage>,
    out_pages: &mut Vec<PackedPage>,
) {
    pack_depth_pages_generic(items, depth, max_dim, scratch_rem, scratch_keep, page_pool, out_pages);
}

/// Packs all `items` (at nesting `depth`) into as many `<= max_dim × max_dim` pages as needed.
pub fn pack_depth_pages(items: &[PackInput], depth: u16, max_dim: u32) -> Vec<PackedPage> {
    if items.is_empty() || max_dim == 0 {
        return Vec::new();
    }
    let mut rem = SmallVec::<PackInput, INLINE_PACK_SCRATCH>::new();
    let mut keep = SmallVec::<PackInput, INLINE_PACK_SCRATCH>::new();
    let mut pool = Vec::new();
    let mut pages = Vec::new();
    pack_depth_pages_generic(items, depth, max_dim, &mut rem, &mut keep, &mut pool, &mut pages);
    pages
}

fn pack_reduced_layout_generic<B: PackBuf<PackInput>, T: PackBuf<PackedTile>>(
    items: &[PackInput],
    max_dim: u32,
    scratch_sort: &mut B,
    scratch_keep: &mut B,
    scratch_tiles: &mut T,
    out: &mut Vec<(usize, [u32; 2], [u32; 2])>,
) -> Option<[u32; 2]> {
    out.clear();
    if items.is_empty()
        || max_dim == 0
        || items.iter().any(|i| i.width > max_dim || i.height > max_dim)
    {
        return None;
    }
    scratch_sort.clear_buf();
    scratch_sort.extend_slice_buf(items);
    sort_pack_inputs(scratch_sort);
    let (best_cw, best_placed) = best_page_width(scratch_sort, max_dim)?;
    if best_placed != scratch_sort.len() {
        return None;
    }
    let size = emit_one_page_generic(scratch_sort, best_cw, max_dim, scratch_tiles, scratch_keep);
    debug_assert_eq!(scratch_tiles.len(), scratch_sort.len());
    let sorted_tiles: &mut [PackedTile] = scratch_tiles;
    rune_core::sort::small_sort_unstable_by(sorted_tiles, |a, b| a.layer_index < b.layer_index);
    out.reserve(sorted_tiles.len());
    for t in sorted_tiles.iter() {
        out.push((t.layer_index, t.atlas_pos, t.size));
    }
    Some(size)
}

/// Scratch-backed variant of [`pack_reduced_layout`] that writes the winning layout into `out`
/// without heap allocation once scratch capacities are warm.
#[inline]
pub(super) fn pack_reduced_layout_into(
    items: &[PackInput],
    max_dim: u32,
    scratch_sort: &mut Vec<PackInput>,
    scratch_keep: &mut Vec<PackInput>,
    scratch_tiles: &mut Vec<PackedTile>,
    out: &mut Vec<(usize, [u32; 2], [u32; 2])>,
) -> Option<[u32; 2]> {
    pack_reduced_layout_generic(items, max_dim, scratch_sort, scratch_keep, scratch_tiles, out)
}

/// Packs the reduced-resolution extents of all Reduced tiles on one atlas page into one tight
/// `<= max_dim × max_dim` scratch layout. Returns `(packed, bucketed_size)`.
pub fn pack_reduced_layout(
    items: &[PackInput],
    max_dim: u32,
) -> Option<(Vec<(usize, [u32; 2], [u32; 2])>, [u32; 2])> {
    if items.is_empty()
        || max_dim == 0
        || items.iter().any(|i| i.width > max_dim || i.height > max_dim)
    {
        return None;
    }
    let mut sort = SmallVec::<PackInput, INLINE_PACK_SCRATCH>::new();
    let mut keep = SmallVec::<PackInput, INLINE_PACK_SCRATCH>::new();
    let mut tiles = SmallVec::<PackedTile, INLINE_PACK_SCRATCH>::new();
    let mut out = Vec::new();
    let size =
        pack_reduced_layout_generic(items, max_dim, &mut sort, &mut keep, &mut tiles, &mut out)?;
    Some((out, size))
}

/// Whether existing physical atlas texture dimensions `have` fit `need` within the strict `1.25×`
/// slack cap measured directly against `reserved_padded_area` (allowing exact `have == need` so
/// a minimum-bucket single small tile never thrashes on identical size).
#[inline]
pub fn within_shrink_budget(have: [u32; 2], need: [u32; 2], reserved_padded_area: u64, max_dim: u32) -> bool {
    if have == need && have[0] <= max_dim && have[1] <= max_dim {
        return true;
    }
    have[0] >= need[0]
        && have[1] >= need[1]
        && have[0] <= max_dim
        && have[1] <= max_dim
        && area_u64(have).saturating_mul(4) <= reserved_padded_area.saturating_mul(5)
}

/// Chooses physical atlas page dimensions with a strict `1.25×` slack cap
/// (`area(have) * 4 <= reserved_padded_area * 5`), shrinking immediately whenever the active or
/// cohort-reserved padded area drops past `1.25×`.
pub fn atlas_page_size(
    have: Option<[u32; 2]>,
    need: [u32; 2],
    reserved_padded_area: u64,
    max_dim: u32,
) -> [u32; 2] {
    match have {
        Some(h) if within_shrink_budget(h, need, reserved_padded_area, max_dim) => h,
        _ => need,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_disjoint_and_in_bounds(pages: &[PackedPage], max_dim: u32) {
        for page in pages {
            assert!(page.size[0] <= max_dim && page.size[1] <= max_dim);
            for (i, a) in page.tiles.iter().enumerate() {
                assert!(a.atlas_pos[0] + a.size[0] <= page.size[0]);
                assert!(a.atlas_pos[1] + a.size[1] <= page.size[1]);
                if i > 0 {
                    assert!(page.tiles[i - 1].layer_index < a.layer_index);
                }
                for b in &page.tiles[i + 1..] {
                    let sep_x = a.atlas_pos[0] + a.size[0] + GUTTER <= b.atlas_pos[0]
                        || b.atlas_pos[0] + b.size[0] + GUTTER <= a.atlas_pos[0];
                    let sep_y = a.atlas_pos[1] + a.size[1] + GUTTER <= b.atlas_pos[1]
                        || b.atlas_pos[1] + b.size[1] + GUTTER <= a.atlas_pos[1];
                    assert!(sep_x || sep_y, "tiles {a:?} and {b:?} overlap or lack gutter");
                }
            }
        }
    }

    #[test]
    fn single_tile_packs_tightly_into_one_page() {
        let one = [PackInput { layer_index: 0, width: 120, height: 80 }];
        let pages = pack_depth_pages(&one, 0, 8192);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].size, [128, 128]);
        assert_eq!(pages[0].tiles[0].atlas_pos, [0, 0]);
        assert_disjoint_and_in_bounds(&pages, 8192);
    }

    #[test]
    fn hundred_and_256_tile_bursts_pack_into_one_tight_page() {
        for &(n, w, h) in &[(100usize, 478u32, 324u32), (256usize, 184u32, 184u32)] {
            let tiles: Vec<PackInput> = (0..n)
                .map(|i| PackInput { layer_index: i, width: w, height: h })
                .collect();
            let pages = pack_depth_pages(&tiles, 0, 8192);
            assert_eq!(pages.len(), 1, "N={n} ({w}x{h}) must fit in 1 page on 8192");
            assert_eq!(pages[0].tiles.len(), n);
            assert_disjoint_and_in_bounds(&pages, 8192);
            let sum_padded = (n as u64) * u64::from(w + GUTTER) * u64::from(h + GUTTER);
            let atlas_area = u64::from(pages[0].size[0]) * u64::from(pages[0].size[1]);
            assert!(
                atlas_area * 100 <= sum_padded * 125,
                "N={n}: atlas area {atlas_area} exceeded 1.25x sum padded {sum_padded}",
            );
        }
    }

    #[test]
    fn dynamic_pages_grow_past_two_without_overflow_cliff() {
        let tiles: Vec<PackInput> = (0..30)
            .map(|i| PackInput { layer_index: i, width: 500, height: 500 })
            .collect();
        let pages = pack_depth_pages(&tiles, 0, 1024);
        assert!(pages.len() > 2, "must grow dynamically past 2 pages, got {}", pages.len());
        let packed: usize = pages.iter().map(|p| p.tiles.len()).sum();
        assert_eq!(packed, 30, "every tile must pack without dropping back to per-layer targets");
        assert_disjoint_and_in_bounds(&pages, 1024);
    }

    #[test]
    fn atlas_page_size_caps_slack_at_1_25x_and_shrinks() {
        let have = [1024, 1024]; // 1,048,576 px^2
        let at_limit = (1024u64 * 1024 * 4).div_ceil(5); // 838,861 px^2 => 1.25x exact
        assert_eq!(atlas_page_size(Some(have), [896, 896], at_limit, 8192), have);
        // Dropping padded area past 1.25x shrinks immediately to `need`.
        let below = 600_000u64;
        assert_eq!(atlas_page_size(Some(have), [768, 768], below, 8192), [768, 768]);
        // Exact-bucket small tile does not thrash.
        assert_eq!(atlas_page_size(Some([64, 64]), [64, 64], 512, 8192), [64, 64]);
    }

    #[test]
    fn best_page_width_and_reduced_layout_guard_zero_max_dim_and_oversized() {
        let one = [PackInput { layer_index: 0, width: 16, height: 16 }];
        let zero = [PackInput { layer_index: 0, width: 0, height: 0 }];
        let two = [
            PackInput { layer_index: 0, width: 16, height: 16 },
            PackInput { layer_index: 1, width: 16, height: 16 },
        ];
        assert_eq!(best_page_width(&one, 0), None);
        assert_eq!(best_page_width(&zero, 0), None);
        assert_eq!(best_page_width(&two, 0), None);
        assert_eq!(pack_reduced_layout(&one, 0), None);

        let mixed_wide = [
            PackInput { layer_index: 0, width: 16, height: 16 },
            PackInput { layer_index: 1, width: 129, height: 16 },
        ];
        let tall = [PackInput { layer_index: 0, width: 16, height: 129 }];
        let mut sort = Vec::new();
        let mut keep = Vec::new();
        let mut tiles = Vec::new();
        let mut out = vec![(99, [0, 0], [8, 8])];
        assert_eq!(pack_reduced_layout_into(&mixed_wide, 128, &mut sort, &mut keep, &mut tiles, &mut out), None);
        assert!(out.is_empty(), "failed reduced pack must clear stale output");
        assert_eq!(pack_reduced_layout(&tall, 128), None);
    }

    #[test]
    fn inline_and_spilled_scratch_match_vec_variants() {
        let mut rem = Vec::new();
        let mut keep = Vec::new();
        let mut pool = Vec::new();
        let mut tiles = Vec::new();
        let mut pages = Vec::new();
        let mut red_out = Vec::new();

        for &n in &[0usize, 1, INLINE_PACK_SCRATCH - 1, INLINE_PACK_SCRATCH, INLINE_PACK_SCRATCH + 1, 36] {
            let items: Vec<PackInput> = (0..n)
                .map(|i| PackInput {
                    layer_index: i ^ 0x3A,
                    width: if i % 11 == 5 { 0 } else { 32 + ((i * 17) as u32 % 49) },
                    height: if i % 13 == 7 { 513 } else { 24 + ((i * 13) as u32 % 41) },
                })
                .collect();
            for &max_dim in &[128u32, 512u32] {
                pages.clear();
                pack_depth_pages_into(&items, 2, max_dim, &mut rem, &mut keep, &mut pool, &mut pages);
                let got = pack_depth_pages(&items, 2, max_dim);
                assert_eq!(got, pages, "depth parity failed for n={n}, max_dim={max_dim}");
                assert_disjoint_and_in_bounds(&got, max_dim);
            }

            let valid: Vec<PackInput> = (0..n)
                .map(|i| PackInput {
                    layer_index: i ^ 0x5C,
                    width: 20 + ((i * 7) as u32 % 29),
                    height: 18 + ((i * 11) as u32 % 25),
                })
                .collect();
            for &max_dim in &[64u32, 512u32] {
                let want = pack_reduced_layout_into(
                    &valid, max_dim, &mut rem, &mut keep, &mut tiles, &mut red_out,
                )
                .map(|sz| (red_out.clone(), sz));
                let got = pack_reduced_layout(&valid, max_dim);
                assert_eq!(got, want, "reduced parity failed for n={n}, max_dim={max_dim}");
            }
        }
    }
}