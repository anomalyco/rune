//! Pure shelf packer for batched blur-atlas pages and reduced-resolution work layouts.
//!
//! Packs every eligible blurred layer (including `N = 1` and nested depths) into tightly bucketed
//! pages with a 1 px transparent gutter between neighbours. Pages grow dynamically when a burst
//! exceeds one `max_dim × max_dim` page rather than overflowing back to per-layer targets.

/// Transparent pixel gutter separating adjacent packed tiles inside an atlas page.
pub const GUTTER: u32 = 1;

/// Atlas texture dimension rounding step (matches `layers::plan::BUCKET`).
pub const ATLAS_BUCKET: u32 = 64;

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
}

/// One packed blur-atlas page at nesting `depth` with bucketed dimensions and tiles sorted by
/// `layer_index` ascending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedPage {
    pub depth: u16,
    pub size: [u32; 2],
    pub tiles: Vec<PackedTile>,
    /// Exact bounding extent `[w, h]` of Direct tiles (`1.33 < sigma <= 3.0`) on this page, or
    /// `None` when no tile on this page runs Direct passes.
    pub direct_extent: Option<[u32; 2]>,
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
            if let Some(d) = p.direct_extent {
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
fn area_u64(size: [u32; 2]) -> u64 {
    u64::from(size[0]).saturating_mul(u64::from(size[1]))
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
            }],
            [bucket_dim(item.width, max_dim), bucket_dim(item.height, max_dim)],
            vec![0],
        );
    }
    let mut max_w = 1u32;
    let mut total_area = 0u64;
    for &item in rem {
        max_w = max_w.max(item.width);
        total_area = total_area.saturating_add(
            u64::from(item.width.saturating_add(GUTTER))
                .saturating_mul(u64::from(item.height.saturating_add(GUTTER))),
        );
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
        tiles.sort_unstable_by_key(|t| t.layer_index);
        pages.push(PackedPage {
            depth,
            size,
            tiles,
            direct_extent: None,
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

/// Chooses physical atlas page dimensions with logarithmic ramp-up hysteresis bounded by
/// `2 × window_area` so staggered entrances avoid frame-to-frame texture churn without unbounded
/// reuse slack.
pub fn atlas_page_size(
    have: Option<[u32; 2]>,
    need: [u32; 2],
    max_dim: u32,
    viewport: (u32, u32),
) -> [u32; 2] {
    let need_area = area_u64(need);
    let win_area = u64::from(viewport.0).saturating_mul(u64::from(viewport.1));
    let max_area = if win_area > 0 {
        win_area.saturating_mul(2).max(need_area)
    } else {
        need_area.saturating_mul(4)
    };
    let shrink_limit = need_area.saturating_mul(4).min(max_area);
    match have {
        Some(h)
            if h[0] >= need[0]
                && h[1] >= need[1]
                && h[0] <= max_dim
                && h[1] <= max_dim
                && area_u64(h) <= shrink_limit =>
        {
            h
        }
        Some(h) => {
            let grown = [0, 1].map(|k| {
                if h[k] < need[k] {
                    h[k].saturating_mul(2).max(need[k]).min(max_dim)
                } else {
                    h[k].min(max_dim)
                }
            });
            if area_u64(grown) <= shrink_limit { grown } else { need }
        }
        None => need,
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
        // 30 tiles of 512x512 on a tiny max_dim=1024 GPU need > 2 pages and must ALL pack.
        let tiles: Vec<PackInput> = (0..30)
            .map(|i| PackInput { layer_index: i, width: 500, height: 500 })
            .collect();
        let pages = pack_depth_pages(&tiles, 0, 1024);
        assert!(pages.len() > 2, "must grow dynamically past 2 pages, got {}", pages.len());
        let packed: usize = pages.iter().map(|p| p.tiles.len()).sum();
        assert_eq!(packed, 30, "every tile must pack without dropping back to per-layer targets");
        assert_disjoint_and_in_bounds(&pages, 1024);
    }
}
