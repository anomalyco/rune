//! Bounded LRU retention of recently-unmounted [`VirtualList`] tables (`keys`, `places`,
//! `measured`, `known`, `row_heights`, prefix sums) so warm tab switches skip full key
//! re-collection (`0..rows.count`), deduplication and height re-measurement.
//!
//! Parked tables live outside `CommitState::virtuals` so mounted-only invariants in `apply`,
//! selection, accessibility, remount eligibility and prune tests stay unchanged. All parked
//! tables are flushed immediately on `CommitState::rest()` and `CommitState::clear_memo()`.

use crate::el::virtual_list::{VirtualList, norm_f32_bits};

/// Maximum number of recently-unmounted virtual tables retained across tabs.
pub(in crate::runtime) const RECENT_VIRTUALS_CAP: usize = 16;

/// Upper bound on total row keys held across all parked virtual tables.
pub(in crate::runtime) const RECENT_VIRTUALS_MAX_KEYS: usize = 65_536;

/// Display/layout environment snapshot used to invalidate parked row measurements when DPI scale,
/// zoom, OS text scale, languages, icon swap size, or cross-axis viewport dimension changed while
/// a tab was unmounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct VirtualParkEnv {
    pub scale_bits: u32,
    pub zoom_bits: u32,
    pub text_scale_bits: u32,
    pub languages_gen: u64,
    pub icon_swap: u64,
    pub viewport_bits: (u32, u32),
}

impl VirtualParkEnv {
    #[inline]
    pub(in crate::runtime) fn new(
        scale: f32,
        zoom: f32,
        text_scale: f32,
        languages_gen: u64,
        icon_swap: u64,
        viewport: (f32, f32),
    ) -> Self {
        Self {
            scale_bits: norm_f32_bits(scale),
            zoom_bits: norm_f32_bits(zoom),
            text_scale_bits: norm_f32_bits(text_scale),
            languages_gen,
            icon_swap,
            viewport_bits: (norm_f32_bits(viewport.0), norm_f32_bits(viewport.1)),
        }
    }

    #[inline]
    fn metrics_match(self, other: Self, horizontal: bool) -> bool {
        self.scale_bits == other.scale_bits
            && self.zoom_bits == other.zoom_bits
            && self.text_scale_bits == other.text_scale_bits
            && self.languages_gen == other.languages_gen
            && self.icon_swap == other.icon_swap
            && if horizontal {
                self.viewport_bits.1 == other.viewport_bits.1
            } else {
                self.viewport_bits.0 == other.viewport_bits.0
            }
    }
}

struct ParkedVirtual {
    path: String,
    list: VirtualList,
    env: VirtualParkEnv,
}

/// Small oldest-first LRU cache of recently-unmounted [`VirtualList`] tables (newest at back).
#[derive(Default)]
pub(crate) struct RecentVirtuals {
    entries: Vec<ParkedVirtual>,
    total_keys: usize,
}

impl RecentVirtuals {
    /// Scrubs all mounted/closure/resource state from `list` and parks its reusable key/height
    /// tables under `path`. Empty lists or lists larger than [`RECENT_VIRTUALS_MAX_KEYS`] are
    /// dropped without parking.
    pub(in crate::runtime) fn park(&mut self, path: String, mut list: VirtualList, env: VirtualParkEnv) {
        self.remove_path(&path);
        let keys_len = list.keys.len();
        if keys_len == 0 || keys_len > RECENT_VIRTUALS_MAX_KEYS {
            return;
        }
        list.prepare_for_park();
        while !self.entries.is_empty()
            && (self.entries.len() >= RECENT_VIRTUALS_CAP
                || self.total_keys.saturating_add(keys_len) > RECENT_VIRTUALS_MAX_KEYS)
        {
            let evicted = self.entries.remove(0);
            self.total_keys = self.total_keys.saturating_sub(evicted.list.keys.len());
        }
        self.total_keys += keys_len;
        self.entries.push(ParkedVirtual { path, list, env });
    }

    /// Pops a parked table for `path`, invalidating stale `measured` heights if orientation or
    /// display/cross-axis metrics changed while unmounted (keeping `keys`/`places` intact).
    pub(in crate::runtime) fn take(
        &mut self,
        path: &str,
        horizontal: bool,
        env: VirtualParkEnv,
    ) -> Option<VirtualList> {
        let idx = self.entries.iter().position(|e| e.path == path)?;
        let mut entry = self.entries.remove(idx);
        self.total_keys = self.total_keys.saturating_sub(entry.list.keys.len());
        if entry.list.horizontal != horizontal {
            entry.list.invalidate_measured(true);
        } else if !entry.env.metrics_match(env, horizontal) {
            entry.list.invalidate_measured(false);
        } else {
            entry.list.arm_restored_cross_check();
        }
        Some(entry.list)
    }

    /// Drops any parked table whose path satisfies `drop_if` (e.g. reused by a non-virtual node).
    pub(in crate::runtime) fn drop_matching(&mut self, mut drop_if: impl FnMut(&str) -> bool) {
        if self.entries.is_empty() {
            return;
        }
        let mut kept_keys = 0usize;
        self.entries.retain(|e| {
            let keep = !drop_if(&e.path);
            if keep {
                kept_keys += e.list.keys.len();
            }
            keep
        });
        self.total_keys = kept_keys;
    }

    /// Drops all parked tables and releases vector capacity.
    pub(in crate::runtime) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_keys = 0;
    }

    fn remove_path(&mut self, path: &str) {
        if let Some(idx) = self.entries.iter().position(|e| e.path == path) {
            let old = self.entries.remove(idx);
            self.total_keys = self.total_keys.saturating_sub(old.list.keys.len());
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, path: &str) -> bool {
        self.entries.iter().any(|e| e.path == path)
    }
}

#[cfg(test)]
#[path = "parked_virtuals_tests.rs"]
mod tests;
