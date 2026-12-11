//! Incremental CSR tile-bin patching for [`CpuPainter`](super::super::CpuPainter)'s bounded
//! localized-patch fast path (`painter/patch.rs`).

use super::{Bins, covers_any_full_tile, opaque_box};
use crate::render::{Instance, Kind};

/// Exclusive upper bound on tile indices encodable in the 31-bit tile field of [`pack_edit`].
pub(in super::super) const MAX_PATCH_TILES: u32 = 1u32 << 31;

/// Packs a single tile-bin membership edit into a sortable `u64`:
/// `(tile << 33) | (inst << 1) | u64::from(add)`.
///
/// Sorting ascending groups edits by tile and, within each tile, by strictly ascending instance
/// painter order.
#[inline]
pub(in super::super) const fn pack_edit(tile: u32, inst: u32, add: bool) -> u64 {
    debug_assert!(tile < MAX_PATCH_TILES);
    ((tile as u64) << 33) | ((inst as u64) << 1) | (add as u64)
}

#[inline]
const fn edit_tile(e: u64) -> usize {
    (e >> 33) as usize
}

#[inline]
const fn edit_inst(e: u64) -> u32 {
    ((e >> 1) & 0xFFFF_FFFF) as u32
}

#[inline]
const fn edit_is_add(e: u64) -> bool {
    (e & 1) != 0
}

/// Whether `i` with viewport-clipped bounds `b` can enter `Bins`'s full-tile occlusion pass
/// (`scratch.full_tile` / `first[t]` / `Bins::covered`) when drawn at top level (`within == TOP`).
///
/// Conservative: returns `true` for any opaque `Rect` or `Effect` whose bounds cover at least one
/// full (or viewport-edge clipped) tile, even if rounded corners or a blur-quiet tile would skip it
/// during `Bins::refill_with_cache`. Narrow bars and small UI primitives return `false` in O(1).
#[inline]
pub(in super::super) fn may_occlude_full_tile(
    i: &Instance,
    b: [i32; 4],
    w: u32,
    h: u32,
    cols: u32,
    rows: u32,
) -> bool {
    matches!(i.kind(), Some(Kind::Rect | Kind::Effect))
        && covers_any_full_tile(b, w, h, cols, rows)
        && opaque_box(i).is_some()
}

impl Bins {
    /// Whether instance `n` is occluded by a later full-tile opaque box in tile `t` and therefore
    /// omitted from `self.tile(t)` (counted in `self.culled` instead).
    ///
    /// In `Bins::refill_with_cache`, whenever `self.covered[t]` is `true`, `first[t] = k + 1`
    /// where `k` is the last full-tile opaque occluder covering tile `t`; `k` itself is always
    /// binned first (`self.tile(t)[0] == k`), and every `n < k` is culled.
    #[inline]
    pub(in super::super) fn is_culled_in_tile(&self, t: usize, n: u32) -> bool {
        self.covered[t] && self.tile(t).first().is_some_and(|&first| n < first)
    }

    /// Applies sorted, unique packed tile-bin edits (`pack_edit`) to `self`'s CSR `start`/`index`
    /// using `spare`'s `start`/`index` buffers as scratch, then swaps them into `self`.
    ///
    /// Untouched tile runs copy in bulk via `extend_from_slice`; each edited tile merges in one
    /// linear two-pointer pass preserving strict ascending painter order and bit-for-bit parity
    /// with a fresh [`Bins::refill`].
    pub(in super::super) fn patch_tiles(&mut self, spare: &mut Bins, edits: &[u64]) {
        if edits.is_empty() {
            return;
        }
        let tiles = self.tile_count();
        debug_assert!(tiles < MAX_PATCH_TILES as usize);
        debug_assert_eq!(self.start.len(), tiles + 1);
        let mut delta: isize = 0;
        for &e in edits {
            delta += if edit_is_add(e) { 1 } else { -1 };
        }
        debug_assert!(self.index.len().checked_add_signed(delta).is_some());
        let expected_len = self.index.len().saturating_add_signed(delta);

        spare.start.clear();
        spare.start.reserve(tiles + 1);
        spare.start.push(0);
        spare.index.clear();
        spare.index.reserve(expected_len);

        let mut cur_tile = 0usize;
        let mut e_idx = 0usize;
        while e_idx < edits.len() {
            let t = edit_tile(edits[e_idx]);
            if cur_tile < t {
                let old_base = self.start[cur_tile] as usize;
                let old_end = self.start[t] as usize;
                let new_base = spare.index.len() as u32;
                let shift = new_base.wrapping_sub(old_base as u32);
                spare
                    .index
                    .extend_from_slice(&self.index[old_base..old_end]);
                for &s in &self.start[cur_tile + 1..=t] {
                    spare.start.push(s.wrapping_add(shift));
                }
            }
            let e_start = e_idx;
            while e_idx < edits.len() && edit_tile(edits[e_idx]) == t {
                e_idx += 1;
            }
            let tile_edits = &edits[e_start..e_idx];
            let old_slice = &self.index[self.start[t] as usize..self.start[t + 1] as usize];
            let mut oi = 0usize;
            for &e in tile_edits {
                let inst = edit_inst(e);
                let run_start = oi;
                while oi < old_slice.len() && old_slice[oi] < inst {
                    oi += 1;
                }
                if oi > run_start {
                    spare.index.extend_from_slice(&old_slice[run_start..oi]);
                }
                if edit_is_add(e) {
                    debug_assert!(
                        oi >= old_slice.len() || old_slice[oi] != inst,
                        "duplicate add in tile {t} for instance {inst}",
                    );
                    spare.index.push(inst);
                } else {
                    debug_assert!(
                        oi < old_slice.len() && old_slice[oi] == inst,
                        "missing remove in tile {t} for instance {inst}",
                    );
                    if oi < old_slice.len() && old_slice[oi] == inst {
                        oi += 1;
                    }
                }
            }
            if oi < old_slice.len() {
                spare.index.extend_from_slice(&old_slice[oi..]);
            }
            spare.start.push(spare.index.len() as u32);
            cur_tile = t + 1;
        }
        if cur_tile < tiles {
            let old_base = self.start[cur_tile] as usize;
            let old_end = self.start[tiles] as usize;
            let new_base = spare.index.len() as u32;
            let shift = new_base.wrapping_sub(old_base as u32);
            spare
                .index
                .extend_from_slice(&self.index[old_base..old_end]);
            for &s in &self.start[cur_tile + 1..=tiles] {
                spare.start.push(s.wrapping_add(shift));
            }
        }

        debug_assert_eq!(spare.start.len(), tiles + 1);
        debug_assert_eq!(spare.index.len(), expected_len);
        debug_assert_eq!(spare.start[tiles] as usize, spare.index.len());
        std::mem::swap(&mut self.start, &mut spare.start);
        std::mem::swap(&mut self.index, &mut spare.index);
    }

    #[cfg(test)]
    pub(in super::super) fn csr_capacities(&self) -> (usize, usize) {
        (self.start.capacity(), self.index.capacity())
    }
}
