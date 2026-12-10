//! Bounded LRU retention of recently-unmounted [`VirtualList`] tables (`keys`, `places`,
//! `measured`, `known`, `row_heights`, prefix sums) so warm tab switches skip full key
//! re-collection (`0..rows.count`), deduplication and height re-measurement.
//!
//! Parked tables live outside `CommitState::virtuals` so mounted-only invariants in `apply`,
//! selection, accessibility, remount eligibility and prune tests stay unchanged. Each table
//! remembers the exact [`VirtualParkEnv`] under which its `measured` heights were laid out
//! (stored inside `VirtualList::heights_cache`) rather than the unmount commit's environment.
//! All parked tables are flushed immediately on `CommitState::rest()` and
//! `CommitState::clear_memo()`.

use crate::el::virtual_list::{VirtualList, VirtualParkEnv};
use crate::runtime::HashMap;

/// Maximum number of recently-unmounted virtual tables retained across tabs.
pub(in crate::runtime) const RECENT_VIRTUALS_CAP: usize = 16;

/// Upper bound on total row keys held across all parked virtual tables.
pub(in crate::runtime) const RECENT_VIRTUALS_MAX_KEYS: usize = 65_536;

struct ParkedVirtual {
    path: String,
    list: VirtualList,
}

/// Small oldest-first LRU cache of recently-unmounted [`VirtualList`] tables (newest at back),
/// plus temporary non-committing probe paths rolled back in `CommitState::discard_measured`.
#[derive(Default)]
pub(crate) struct RecentVirtuals {
    entries: Vec<ParkedVirtual>,
    total_keys: usize,
    probe_paths: Vec<String>,
}

impl RecentVirtuals {
    /// Scrubs all mounted/closure/resource state from `list` and parks its reusable key/height
    /// tables under `path`. If `list` has no uniform `measured_env` (never laid out, or mixed
    /// across environments while live), stale `measured` heights are invalidated immediately so
    /// only `keys`/`places`/`known` are retained.
    pub(in crate::runtime) fn park(&mut self, path: String, mut list: VirtualList) {
        self.remove_path(&path);
        let keys_len = list.keys.len();
        if keys_len == 0 || keys_len > RECENT_VIRTUALS_MAX_KEYS {
            return;
        }
        if list.measured_env().is_none() {
            list.invalidate_measured(false);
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
        self.entries.push(ParkedVirtual { path, list });
    }

    /// Pops a parked table for `path` and marks it `restored_pending` for the active commit,
    /// invalidating stale `measured` heights if orientation or display/cross-axis metrics changed
    /// since the table's recorded `measured_env` (keeping `keys`/`places` intact).
    pub(in crate::runtime) fn take(
        &mut self,
        path: &str,
        horizontal: bool,
        env: VirtualParkEnv,
    ) -> Option<VirtualList> {
        let idx = self.entries.iter().position(|e| e.path == path)?;
        let mut entry = self.entries.remove(idx);
        self.total_keys = self.total_keys.saturating_sub(entry.list.keys.len());
        entry.list.mark_restored(horizontal, env);
        Some(entry.list)
    }

    /// Records a temporary `VirtualList` inserted into `CommitState::virtuals` by a
    /// non-committing `measure_pass(..., false)` probe (`content_height` / `measure_content`) so
    /// `rollback_probes` removes it in `discard_measured` without shadowing any parked entry.
    pub(in crate::runtime) fn note_probe(&mut self, path: &str) {
        self.probe_paths.push(path.to_owned());
    }

    /// Removes any temporary non-committing probe entries added to `virtuals`.
    pub(in crate::runtime) fn rollback_probes(&mut self, virtuals: &mut HashMap<String, VirtualList>) {
        for path in self.probe_paths.drain(..) {
            virtuals.remove(&path);
        }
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
        self.probe_paths.clear();
        self.probe_paths.shrink_to_fit();
    }

    /// Estimates heap bytes retained by parked virtual tables and probe tracking.
    pub(in crate::runtime) fn estimated_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<ParkedVirtual>()
            + self.entries.iter().map(|e| e.path.capacity() + virtual_list_estimated_bytes(&e.list)).sum::<usize>()
            + self.probe_paths.capacity() * size_of::<String>()
            + self.probe_paths.iter().map(String::capacity).sum::<usize>()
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

/// Estimates heap bytes owned by one [`VirtualList`] across its key, lookup, measurement,
/// mounted-window, and offscreen-selection tables.
pub(super) fn virtual_list_estimated_bytes(v: &VirtualList) -> usize {
    let n = v.keys.len();
    let keys_bytes = v.keys.capacity() * size_of::<String>()
        + v.keys.iter().map(String::capacity).sum::<usize>();
    // Private per-row tables in `VirtualList` scale directly with `keys.len()`:
    // `places.by_hash` (`HashMap<u64, usize>` at ~87.5% max load + 1 ctrl byte/bucket),
    // `measured: Vec<Option<f32>>`, `born: Vec<u64>`, and `known: Vec<Option<f32>>` when present.
    let private_per_row = if n == 0 {
        0
    } else {
        let places_buckets = (n.saturating_mul(8) / 7 + 1).next_power_of_two().max(4);
        places_buckets * (size_of::<(u64, usize)>() + 1)
            + n * (size_of::<Option<f32>>() + size_of::<u64>())
            + if v.has_known_heights() { n * size_of::<Option<f32>>() } else { 0 }
    };
    let entering_bytes = v.entering.capacity() * (size_of::<String>() + 1)
        + v.entering.iter().map(String::capacity).sum::<usize>();
    let shown_bytes = v.shown.capacity() * (size_of::<String>() + 1)
        + v.shown.iter().map(String::capacity).sum::<usize>();
    let drawn_bytes = v.drawn.capacity() * size_of::<String>()
        + v.drawn.iter().map(String::capacity).sum::<usize>();
    let strings_bytes = v.scroll_path.capacity()
        + v.focused_row.as_ref().map_or(0, String::capacity)
        + v.selected_row.as_ref().map_or(0, String::capacity)
        + v.reveal_selected.as_ref().map_or(0, String::capacity)
        + v.anchor.as_ref().map_or(0, |(k, _)| k.capacity());
    let sticky_bytes = v.sticky_headers.as_ref().map_or(0, |h| h.len() * size_of::<usize>());
    let stored_bytes = v.selection.stored.capacity() * (size_of::<(usize, crate::El)>() + 1);
    keys_bytes
        + private_per_row
        + entering_bytes
        + shown_bytes
        + drawn_bytes
        + strings_bytes
        + sticky_bytes
        + stored_bytes
}

/// Estimates total heap bytes held by `CommitState`'s live and parked virtual-list tables.
pub(super) fn virtuals_estimated_bytes(
    virtuals: &HashMap<String, VirtualList>,
    recent_virtuals: &RecentVirtuals,
    virtual_culled: &crate::runtime::HashSet<String>,
    virtual_inputs: &HashMap<String, Box<crate::el::InputSpec>>,
) -> usize {
    let live = virtuals.capacity() * (size_of::<(String, VirtualList)>() + 1)
        + virtuals.iter().map(|(k, v)| k.capacity() + virtual_list_estimated_bytes(v)).sum::<usize>();
    let culled = virtual_culled.capacity() * (size_of::<String>() + 1)
        + virtual_culled.iter().map(String::capacity).sum::<usize>();
    let inputs = virtual_inputs.capacity() * (size_of::<(String, Box<crate::el::InputSpec>)>() + 1)
        + virtual_inputs.keys().map(|k| k.capacity() + size_of::<crate::el::InputSpec>()).sum::<usize>();
    live + recent_virtuals.estimated_bytes() + culled + inputs
}

#[cfg(test)]
#[path = "parked_virtuals_tests.rs"]
mod tests;
