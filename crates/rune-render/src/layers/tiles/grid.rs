//! Tile coordinate packing, visible tile grid intersection, and tile residency checks.

use std::collections::HashMap;

use super::{CACHE_TILE_SIZE, MAX_TILED_CACHE_DIM, MAX_TILED_COORD, MAX_VISIBLE_TILES_PER_LAYER, TILE_BUCKET};

/// Per-node tile residency record stored on `Atlas::resident_cache_tiles`:
/// `(signature, tile_size, [layer_w, layer_h], sorted_row_major_packed_coords)`.
pub type ResidentTileEntry = (u64, u32, [u32; 2], Vec<u64>);

/// Returns `true` when `edges` (`[x0, y0, x1, y1]`, device px) are finite, non-empty, within
/// [`MAX_TILED_COORD`], and within [`MAX_TILED_CACHE_DIM`] per axis.
#[inline]
pub fn can_tile_cache_bounds(edges: [f32; 4]) -> bool {
    if !edges.iter().all(|v| v.is_finite() && v.abs() <= MAX_TILED_COORD) {
        return false;
    }
    let w = edges[2] - edges[0];
    let h = edges[3] - edges[1];
    w > 0.0 && h > 0.0 && w <= MAX_TILED_CACHE_DIM as f32 && h <= MAX_TILED_CACHE_DIM as f32
}

/// Packs `(col, row)` into a sortable `u64` in row-major order (`row` in high 32 bits).
#[inline]
pub const fn pack_tile_coord(col: u32, row: u32) -> u64 {
    ((row as u64) << 32) | (col as u64)
}

/// Unique cache identity for one tile of a cached subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub node: u64,
    pub sig: u64,
    pub col: u32,
    pub row: u32,
}

/// Placement of one visible tile in window device pixels alongside its 64-px bucket size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TilePlacement {
    pub col: u32,
    pub row: u32,
    pub rect: [f32; 4],
    pub bucket: [u32; 2],
}

/// Pure geometric layout of a tiled layer's grid and visible tile window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileGrid {
    pub origin: [f32; 2],
    pub layer_size: [u32; 2],
    pub tile_size: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub cols: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub rows: u32,
    pub col_start: u32,
    pub col_end: u32,
    pub row_start: u32,
    pub row_end: u32,
}

impl TileGrid {
    /// Returns the tile edge length usable under `max_dim` (64-px aligned, up to [`CACHE_TILE_SIZE`]).
    #[inline]
    pub const fn effective_tile_size(max_dim: u32) -> Option<u32> {
        if max_dim < TILE_BUCKET {
            return None;
        }
        let aligned = (max_dim / TILE_BUCKET) * TILE_BUCKET;
        Some(if aligned < CACHE_TILE_SIZE { aligned } else { CACHE_TILE_SIZE })
    }

    /// Computes a layer's tile grid and the subset of tiles intersecting `vis`.
    /// Returns `None` if `tile_size` is invalid or `edges`/`vis` are non-finite or out of bounds.
    pub fn compute(edges: [f32; 4], vis: [f32; 4], tile_size: u32) -> Option<Self> {
        if tile_size < TILE_BUCKET || !tile_size.is_multiple_of(TILE_BUCKET) {
            return None;
        }
        if !vis.iter().all(|v| v.is_finite()) {
            return None;
        }
        let snapped = [edges[0].floor(), edges[1].floor(), edges[2].ceil(), edges[3].ceil()];
        if !can_tile_cache_bounds(snapped) {
            return None;
        }
        let layer_w = (snapped[2] - snapped[0]) as u32;
        let layer_h = (snapped[3] - snapped[1]) as u32;
        if layer_w == 0 || layer_h == 0 {
            return None;
        }
        let cols = layer_w.div_ceil(tile_size);
        let rows = layer_h.div_ceil(tile_size);
        let ix0 = vis[0].max(snapped[0]).min(snapped[2]);
        let iy0 = vis[1].max(snapped[1]).min(snapped[3]);
        let ix1 = vis[2].max(snapped[0]).min(snapped[2]);
        let iy1 = vis[3].max(snapped[1]).min(snapped[3]);
        let (col_start, col_end, row_start, row_end) = if ix1 <= ix0 || iy1 <= iy0 {
            (0, 0, 0, 0)
        } else {
            let lx0 = (ix0 - snapped[0]).floor().max(0.0) as u32;
            let ly0 = (iy0 - snapped[1]).floor().max(0.0) as u32;
            let lx1 = (ix1 - snapped[0]).ceil().max(0.0).min(layer_w as f32) as u32;
            let ly1 = (iy1 - snapped[1]).ceil().max(0.0).min(layer_h as f32) as u32;
            if lx1 <= lx0 || ly1 <= ly0 {
                (0, 0, 0, 0)
            } else {
                (lx0 / tile_size, lx1.div_ceil(tile_size).min(cols), ly0 / tile_size, ly1.div_ceil(tile_size).min(rows))
            }
        };
        Some(Self {
            origin: [snapped[0], snapped[1]],
            layer_size: [layer_w, layer_h],
            tile_size,
            #[cfg(any(test, feature = "test-hooks"))]
            cols,
            #[cfg(any(test, feature = "test-hooks"))]
            rows,
            col_start,
            col_end,
            row_start,
            row_end,
        })
    }

    /// Number of tiles intersecting `vis`.
    #[inline]
    pub fn visible_count(&self) -> usize {
        let vc = self.col_end.saturating_sub(self.col_start) as usize;
        let vr = self.row_end.saturating_sub(self.row_start) as usize;
        vc.saturating_mul(vr)
    }

    /// Window-space rect and 64-px bucket size for tile `(col, row)`.
    #[inline]
    pub fn placement(&self, col: u32, row: u32) -> TilePlacement {
        let tx0 = col.saturating_mul(self.tile_size);
        let ty0 = row.saturating_mul(self.tile_size);
        let tx1 = tx0.saturating_add(self.tile_size).min(self.layer_size[0]);
        let ty1 = ty0.saturating_add(self.tile_size).min(self.layer_size[1]);
        let tw = tx1.saturating_sub(tx0);
        let th = ty1.saturating_sub(ty0);
        let bucket = [tw.div_ceil(TILE_BUCKET) * TILE_BUCKET, th.div_ceil(TILE_BUCKET) * TILE_BUCKET];
        TilePlacement {
            col,
            row,
            rect: [self.origin[0] + tx0 as f32, self.origin[1] + ty0 as f32, tw as f32, th as f32],
            bucket,
        }
    }

    /// Iterates visible tiles in deterministic row-major order.
    pub fn visible_tiles(&self) -> impl Iterator<Item = TilePlacement> + '_ {
        (self.row_start..self.row_end)
            .flat_map(move |row| (self.col_start..self.col_end).map(move |col| self.placement(col, row)))
    }
}

/// Returns `true` when every visible tile in `grid` appears in sorted `sorted_coords`.
pub fn all_visible_tiles_resident(sorted_coords: &[u64], grid: &TileGrid) -> bool {
    if grid.visible_count() == 0 {
        return false;
    }
    let span = (grid.col_end - grid.col_start) as usize;
    for row in grid.row_start..grid.row_end {
        let first = pack_tile_coord(grid.col_start, row);
        let Ok(pos) = sorted_coords.binary_search(&first) else {
            return false;
        };
        if pos + span > sorted_coords.len() {
            return false;
        }
        for offset in 1..span {
            if sorted_coords[pos + offset] != first + offset as u64 {
                return false;
            }
        }
    }
    true
}

/// Checks whether every tile of `(node, sig)` intersecting `vis` is currently resident on the GPU.
pub fn tiled_cache_resident(
    map: &HashMap<u64, ResidentTileEntry>,
    node: u64,
    sig: u64,
    edges: [f32; 4],
    vis: [f32; 4],
) -> bool {
    let Some((res_sig, tile_size, res_size, coords)) = map.get(&node) else {
        return false;
    };
    if *res_sig != sig {
        return false;
    }
    let Some(grid) = TileGrid::compute(edges, vis, *tile_size) else {
        return false;
    };
    grid.layer_size == *res_size
        && grid.visible_count() <= MAX_VISIBLE_TILES_PER_LAYER
        && all_visible_tiles_resident(coords, &grid)
}
