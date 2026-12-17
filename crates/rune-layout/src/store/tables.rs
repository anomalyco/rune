//! Zero-dependency FxHash side-table helpers for [`super::LayoutStore`].

use core::hash::{BuildHasherDefault, Hasher};
use std::collections::{HashMap, HashSet};

use crate::geom::Line;
use crate::types::{DetailedGridInfo, DetailedGridItemsInfo, DetailedGridTracksInfo};

use super::UNMOUNTED;

#[derive(Default)]
pub(crate) struct FxU64(u64);

impl Hasher for FxU64 {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn finish(&self) -> u64 {
        self.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

pub(crate) type KeyMap<V> = HashMap<u64, V, BuildHasherDefault<FxU64>>;
pub(super) type PtrSet = HashSet<usize, BuildHasherDefault<FxU64>>;

#[inline]
pub(super) fn key_map_bytes<V>(map: &KeyMap<V>) -> usize {
    let cap = map.capacity();
    if cap == 0 {
        0
    } else {
        let buckets = cap.saturating_mul(8).div_ceil(7).next_power_of_two().max(4);
        buckets * (core::mem::size_of::<(u64, V)>() + 1)
    }
}

#[inline]
pub(super) fn detailed_grid_info_bytes(info: &DetailedGridInfo) -> usize {
    let tracks_bytes = |t: &DetailedGridTracksInfo| {
        t.positions.capacity() * core::mem::size_of::<Line<f32>>()
            + t.collapsed_tracks.capacity() * core::mem::size_of::<core::ops::Range<usize>>()
    };
    core::mem::size_of::<DetailedGridInfo>()
        + tracks_bytes(&info.rows)
        + tracks_bytes(&info.columns)
        + info.items.capacity() * core::mem::size_of::<DetailedGridItemsInfo>()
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
    let Some(scaled) = cap.checked_mul(8) else { return usize::MAX };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else { return usize::MAX };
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
        if let Some(&new_s) = remap_table.get(old_s as usize) && new_s != UNMOUNTED {
            next.insert(new_s as u64, val);
        }
    }
    *map = next;
}