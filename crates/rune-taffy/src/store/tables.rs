//! Dense/side-table helpers for [`super::LayoutStore`]: `FxU64` hashing, inset persistence,
//! slot resource release, and map trimming/remapping.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use taffy::DetailedGridInfo;
use taffy::tree::DetailedLayoutInfo;

use super::UNMOUNTED;
use super::slot::{INSET_INLINE_PAD, INSET_SIDE, INSET_ZERO, RetainedSlot};
use super::uniform_grid::UniformGridCache;
use crate::cache::{CacheOverflowPool, NO_OVERFLOW};
use crate::style::CompactStyle;

#[derive(Default)]
pub(crate) struct FxU64(u64);

impl Hasher for FxU64 {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

pub(crate) type KeyMap<V> = HashMap<u64, V, BuildHasherDefault<FxU64>>;
pub(super) type PtrSet = HashSet<usize, BuildHasherDefault<FxU64>>;

#[inline]
pub(super) fn preserve_inline_inset(
    slot: &mut RetainedSlot,
    slot_id: u32,
    new_style: &CompactStyle,
    resolved_insets: &mut KeyMap<[f32; 4]>,
) {
    if slot.inset_mode() == INSET_INLINE_PAD
        && let Some(old_pad) = slot.style.inline_length_padding()
        && new_style
            .inline_length_padding()
            .map(|p| p.map(f32::to_bits))
            != Some(old_pad.map(f32::to_bits))
    {
        resolved_insets.insert(slot_id as u64, old_pad);
        slot.set_inset_mode(INSET_SIDE);
    }
}

#[inline]
pub(super) fn apply_parked_inset(
    slot_id: u32,
    style: &CompactStyle,
    prev_mode: u32,
    inset: [f32; 4],
    resolved_insets: &mut KeyMap<[f32; 4]>,
) -> u32 {
    let inset_bits = inset.map(f32::to_bits);
    if inset_bits == [0; 4] {
        if prev_mode == INSET_SIDE {
            resolved_insets.remove(&(slot_id as u64));
        }
        INSET_ZERO
    } else if style
        .inline_length_padding()
        .is_some_and(|p| p.map(f32::to_bits) == inset_bits)
    {
        if prev_mode == INSET_SIDE {
            resolved_insets.remove(&(slot_id as u64));
        }
        INSET_INLINE_PAD
    } else {
        resolved_insets.insert(slot_id as u64, inset);
        INSET_SIDE
    }
}

#[inline]
pub(super) fn clear_slot_resources(
    slot: &mut RetainedSlot,
    slot_id: u32,
    cache_overflows: &mut CacheOverflowPool,
    grid_infos: &mut KeyMap<DetailedLayoutInfo>,
    uniform_grids: &mut KeyMap<UniformGridCache>,
    resolved_insets: &mut KeyMap<[f32; 4]>,
) {
    if slot.cache_overflow != NO_OVERFLOW {
        cache_overflows.release(&mut slot.cache_overflow);
    }
    if slot.inset_mode() == INSET_SIDE {
        resolved_insets.remove(&(slot_id as u64));
    }
    if !grid_infos.is_empty() {
        grid_infos.remove(&(slot_id as u64));
    }
    if !uniform_grids.is_empty() {
        uniform_grids.remove(&(slot_id as u64));
    }
    *slot = RetainedSlot::empty();
}

#[inline]
pub(super) fn key_map_bytes<V>(map: &KeyMap<V>) -> usize {
    let cap = map.capacity();
    if cap == 0 {
        0
    } else {
        // hashbrown allocates power-of-two bucket tables with a 7/8 max load factor.
        let buckets = cap.saturating_mul(8).div_ceil(7).next_power_of_two().max(4);
        buckets * (core::mem::size_of::<(u64, V)>() + 1)
    }
}

#[inline]
pub(super) fn detailed_grid_info_bytes(info: &DetailedGridInfo) -> usize {
    let tracks_bytes = |t: &taffy::DetailedGridTracksInfo| {
        t.positions.capacity() * core::mem::size_of::<taffy::geometry::Line<f32>>()
            + t.collapsed_tracks.capacity() * core::mem::size_of::<core::ops::Range<usize>>()
    };
    core::mem::size_of::<DetailedGridInfo>()
        + tracks_bytes(&info.rows)
        + tracks_bytes(&info.columns)
        + info.items.capacity() * core::mem::size_of::<taffy::DetailedGridItemsInfo>()
}

#[inline]
pub(super) fn hash_set_bytes(set: &PtrSet) -> usize {
    let cap = set.capacity();
    if cap == 0 {
        0
    } else {
        let buckets = cap.saturating_mul(8).div_ceil(7).next_power_of_two().max(4);
        buckets * (core::mem::size_of::<usize>() + 1)
    }
}

/// Exact usable element capacity `hashbrown` allocates for `shrink_to(cap)` / `with_capacity(cap)`
/// when entry size is `>= 4` bytes (every `KeyMap<V>` holds at least a `u64` key, and `PtrSet`
/// holds `usize`, so hashbrown's `<= 3`-byte SIMD minimum never applies).
///
/// Maps `0 -> 0`, `1..=3 -> 3` (4 buckets), `4..=7 -> 7` (8 buckets), and for `>= 8`
/// `buckets = ((cap * 8) / 7).next_power_of_two()` with `(buckets / 8) * 7` usable entries.
#[inline]
pub(super) const fn key_map_usable_cap(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    if cap <= 3 {
        return 3;
    }
    if cap <= 7 {
        return 7;
    }
    let Some(scaled) = cap.checked_mul(8) else {
        return usize::MAX;
    };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else {
        return usize::MAX;
    };
    (buckets / 8) * 7
}

#[inline]
pub(super) fn shrink_key_map<V>(map: &mut KeyMap<V>, idle_rest: bool, active_floor: usize) {
    if map.is_empty() {
        if map.capacity() > 0 && (idle_rest || map.capacity() > active_floor) {
            *map = KeyMap::default();
        }
        return;
    }
    let keep = if idle_rest {
        map.len()
    } else {
        map.len().saturating_mul(2).max(active_floor)
    };
    if map.capacity() > key_map_usable_cap(keep) {
        map.shrink_to(keep);
    }
}

#[inline]
pub(super) fn remap_key_map<V>(
    map: &mut KeyMap<V>,
    remap_table: &[u32],
    idle_rest: bool,
    active_floor: usize,
) {
    if map.is_empty() {
        if map.capacity() > 0 {
            *map = KeyMap::default();
        }
        return;
    }
    let cap = if idle_rest {
        map.len()
    } else {
        map.len().saturating_mul(2).max(active_floor)
    };
    let mut next = KeyMap::with_capacity_and_hasher(cap, Default::default());
    for (old_s, val) in map.drain() {
        if let Some(&new_s) = remap_table.get(old_s as usize)
            && new_s != UNMOUNTED
        {
            next.insert(new_s as u64, val);
        }
    }
    *map = next;
}
