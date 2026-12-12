//! Pure shelf packer for batched blur-atlas pages and reduced-resolution work layouts.
//!
//! Packs every eligible blurred layer (including `N = 1`, nested depths, and Frame-1 presence
//! cohorts with delayed reservations) into tightly bucketed pages with a 1 px transparent gutter
//! between neighbours. Physical atlas slack is strictly capped at `1.25×` of the active/reserved
//! padded area and shrinks as soon as padded area drops past `1.25×`.

/// Transparent pixel gutter separating adjacent packed tiles inside an atlas page.
pub const GUTTER: u32 = 1;

/// Atlas texture dimension rounding step (matches `layers::plan::BUCKET`).
pub const ATLAS_BUCKET: u32 = 64;

/// One viewport-visible entering/exiting presence-blur reservation collected during paint
/// (including delayed nodes still waiting at `opacity == 0`) so Frame 1 packs the full cohort
/// into a single atlas allocation with zero mid-entrance reallocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlurCohortSlot {
    /// Stable node identity (`NodeId.0`).
    pub node_id: u64,
    /// Resting padded bounding box `[x, y, w, h]` in device pixels (including child drop-shadow
    /// bleed and initial `ceil(3 * max_sigma_px)` blur halo).
    pub rect: [i32; 4],
    /// True when the slot's initial presence sigma exceeds `SMALL_SIGMA_MAX` (needs Direct/Reduced
    /// scratch when it wakes so staggered rows never drop and reallocate `ScratchPool::primary`).
    pub needs_direct_scratch: bool,
}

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackInput {
    pub layer_index: usize,
    pub width: u32,
    pub height: u32,
}

/// One packed tile slot inside a [`PackedPage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

fn pack_one_page(
    rem: &[PackInput],
    page_w: u32,
    max_dim: u32,
) -> (Vec<PackedTile>, [u32; 2], Vec<usize>) {
    let mut tiles = Vec::new();
    let mut placed_indices = Vec::new();
    let mut shelf_x = 0u32;
    let mut shelf_y = 0u32;
    let mut shelf_h = 0u32;
    let mut used_w = 0u32;
    let mut used_h = 0u32;

    for (idx, &item) in rem.iter().enumerate() {
        if item.width > page_w || item.height > max_dim {
            continue;
        }
        let (ax, ay, next_shelf_x, next_shelf_y, next_shelf_h) = if shelf_x == 0 {
            if shelf_y.saturating_add(item.height) > max_dim {
                continue;
            }
            (0, shelf_y, item.width.saturating_add(GUTTER), shelf_y, item.height)
        } else if shelf_x.saturating_add(item.width) <= page_w
            && shelf_y.saturating_add(shelf_h.max(item.height)) <= max_dim
        {
            (
                shelf_x,
                shelf_y,
                shelf_x.saturating_add(item.width).saturating_add(GUTTER),
                shelf_y,
                shelf_h.max(item.height),
            )
        } else {
            let new_y = shelf_y.saturating_add(shelf_h).saturating_add(GUTTER);
            if new_y.saturating_add(item.height) > max_dim {
                continue;
            }
            (0, new_y, item.width.saturating_add(GUTTER), new_y, item.height)
        };

        used_w = used_w.max(ax.saturating_add(item.width));
        used_h = used_h.max(ay.saturating_add(item.height));
        shelf_x = next_shelf_x;
        shelf_y = next_shelf_y;
        shelf_h = next_shelf_h;
        tiles.push(PackedTile {
            layer_index: item.layer_index,
            atlas_pos: [ax, ay],
            size: [item.width, item.height],
            capture_rect: [0, 0, item.width as i32, item.height as i32],
            sub_offset: [0, 0],
            sub_size: [item.width, item.height],
        });
        placed_indices.push(idx);
    }

    let size = if tiles.is_empty() {
        [0, 0]
    } else {
        [bucket_dim(used_w, max_dim), bucket_dim(used_h, max_dim)]
    };
    (tiles, size, placed_indices)
}

fn best_page(rem: &[PackInput], max_dim: u32) -> (Vec<PackedTile>, [u32; 2], Vec<usize>) {
    if rem.len() == 1 {
        let item = rem[0];
        if item.width > max_dim || item.height > max_dim {
            return Default::default();
        }
        return (
            vec![PackedTile {
                layer_index: item.layer_index,
                atlas_pos: [0, 0],
                size: [item.width, item.height],
                capture_rect: [0, 0, item.width as i32, item.height as i32],
                sub_offset: [0, 0],
                sub_size: [item.width, item.height],
            }],
            [bucket_dim(item.width, max_dim), bucket_dim(item.height, max_dim)],
            vec![0],
        );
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
        let cols = (base_cols as i32 + delta).max(1) as u32;
        let raw = cols
            .saturating_mul(step_w)
            .saturating_sub(GUTTER)
            .min(max_dim);
        push_cand(raw);
    }
    push_cand(max_dim);

    let mut best: Option<(Vec<PackedTile>, [u32; 2], Vec<usize>)> = None;
    for &cw in &candidates[..cand_len] {
        let (tiles, size, placed) = pack_one_page(rem, cw, max_dim);
        if tiles.is_empty() {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bt, bs, _)) => {
                tiles.len() > bt.len()
                    || (tiles.len() == bt.len() && area_u64(size) < area_u64(*bs))
            }
        };
        if better {
            best = Some((tiles, size, placed));
        }
    }
    best.unwrap_or_default()
}

/// Packs all `items` (at nesting `depth`) into as many `<= max_dim × max_dim` pages as needed.
pub fn pack_depth_pages(items: &[PackInput], depth: u16, max_dim: u32) -> Vec<PackedPage> {
    if items.is_empty() || max_dim == 0 {
        return Vec::new();
    }
    let mut rem: Vec<PackInput> = items
        .iter()
        .copied()
        .filter(|i| i.width > 0 && i.height > 0 && i.width <= max_dim && i.height <= max_dim)
        .collect();
    if rem.is_empty() {
        return Vec::new();
    }
    rem.sort_unstable_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.layer_index.cmp(&b.layer_index))
    });

    let mut pages = Vec::new();
    while !rem.is_empty() {
        let (mut tiles, size, placed) = best_page(&rem, max_dim);
        if tiles.is_empty() {
            break;
        }
        let reserved_padded_area = tiles
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(padded_tile_area(t.size)));
        tiles.sort_unstable_by_key(|t| t.layer_index);
        pages.push(PackedPage {
            depth,
            size,
            reserved_padded_area,
            tiles,
            cohort_slots: Vec::new(),
            direct_extent: None,
            cohort_direct_reserve: None,
            reduced_tiles: Vec::new(),
            reduced_extent: None,
        });
        if placed.len() == rem.len() {
            break;
        }
        let mut keep = Vec::with_capacity(rem.len() - placed.len());
        let mut p_cursor = 0usize;
        for (i, item) in rem.into_iter().enumerate() {
            if p_cursor < placed.len() && placed[p_cursor] == i {
                p_cursor += 1;
            } else {
                keep.push(item);
            }
        }
        rem = keep;
    }
    pages
}

/// Packs the reduced-resolution extents of all Reduced tiles on one atlas page into one tight
/// `<= max_dim × max_dim` scratch layout. Returns `(packed, bucketed_size)`.
pub fn pack_reduced_layout(
    items: &[PackInput],
    max_dim: u32,
) -> Option<(Vec<(usize, [u32; 2], [u32; 2])>, [u32; 2])> {
    if items.is_empty() || max_dim == 0 {
        return None;
    }
    let mut sorted = items.to_vec();
    sorted.sort_unstable_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.layer_index.cmp(&b.layer_index))
    });
    let (mut tiles, size, placed) = best_page(&sorted, max_dim);
    if placed.len() != sorted.len() || tiles.is_empty() {
        return None;
    }
    tiles.sort_unstable_by_key(|t| t.layer_index);
    let out = tiles
        .into_iter()
        .map(|t| (t.layer_index, t.atlas_pos, t.size))
        .collect();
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
}