//! Outlined cold retention paths for [`MemoCache`]: full-scan `keep_since` fallback, sparse
//! table and entry shrinking, and opt-in `procwatch` gauge synchronization.

#![forbid(unsafe_code)]

use super::super::{Entry, EntryKey, MemoCache, reads_heap_bytes};
use super::wheel::{ColdOutcome, classify_cold_entry, push_cold_wheel, take_cleared_wheel};
use super::wheel_rc::{entry_has_shared_rc, record_shared_rc_map, take_cleared_shared_rc};
use super::{
    entry_cold_bytes, map_cap_bytes, map_overhead_bytes, remove_retained_key, set_cap_bytes,
    vec_cap_bytes,
};

pub(super) struct FullScanArgs {
    pub(super) effective_since: u64,
    pub(super) epoch: u64,
    pub(super) now_s: f64,
    pub(super) gauges_on: bool,
    pub(super) before: usize,
}

pub(super) struct ColdBudget {
    pub(super) grace: u64,
    pub(super) max_cold: usize,
    pub(super) max_cold_bytes: u64,
    pub(super) vrow_max_entries: usize,
    pub(super) vrow_max_bytes: u64,
    pub(super) default_budget: bool,
}

impl MemoCache {
    /// Capacity total for `MemoCache` map tables (`pure_counts`, `retained_index`, and entry-map
    /// slack/key overhead) plus scratch containers, leased on `MEMO_LIVE_GAUGE` when
    /// `procwatch::gauges_enabled()`. Runtime reuse maps/scratch hold a companion lease on
    /// `MEMO_LIVE_GAUGE`.
    #[cold]
    #[inline(never)]
    pub(super) fn table_and_scratch_bytes(&self) -> usize {
        let mut bytes = map_overhead_bytes(&self.entries)
            .saturating_add(map_overhead_bytes(&self.digest_entries))
            .saturating_add(map_cap_bytes(&self.pure_counts))
            .saturating_add(self.id_scratch.capacity())
            .saturating_add(vec_cap_bytes(&self.nested_scratch))
            .saturating_add(set_cap_bytes(&self.dead_built_ids))
            .saturating_add(vec_cap_bytes(&self.retained_dirty))
            .saturating_add(self.dropped_virtual_rows.heap_bytes())
            .saturating_add(vec_cap_bytes(&self.cold_evict_scratch))
            .saturating_add(self.ghost.heap_bytes())
            .saturating_add(self.retention.heap_bytes())
            .saturating_add(map_cap_bytes(&self.retained_index));
        for keys in self.retained_index.values() {
            bytes = bytes.saturating_add(set_cap_bytes(keys));
        }
        bytes
    }

    #[cold]
    #[inline(never)]
    pub(super) fn sync_closure_gauges(&mut self) {
        let (mut live_c, mut cold_c) = (0usize, 0usize);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let extra = e.built.closure_extra_bytes;
            if extra > 0 {
                if e.cold.cold_since != 0 {
                    cold_c = cold_c.saturating_add(extra);
                } else {
                    live_c = live_c.saturating_add(extra);
                }
            }
        }
        self.gauges.set_closures(live_c, cold_c);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn sync_gauges_cold(&mut self) {
        if self.retention.counters_exact && !self.retention.shared_rc.is_empty() {
            self.retention.invalidate();
        }
        let (mut live, mut cold) = (0u64, 0u64);
        let (mut live_c, mut cold_c) = (0usize, 0usize);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e);
            let extra = e.built.closure_extra_bytes;
            if e.cold.cold_since != 0 {
                cold = cold.saturating_add(b);
                cold_c = cold_c.saturating_add(extra);
            } else {
                live = live.saturating_add(b);
                live_c = live_c.saturating_add(extra);
            }
        }
        self.gauges.set(live, cold);
        self.gauges.set_closures(live_c, cold_c);
        self.gauges.set_tables(self.table_and_scratch_bytes());
    }

    #[cold]
    #[inline(never)]
    pub(super) fn note_insert_gauges(
        &mut self,
        prev: Option<Entry>,
        old_bytes: u64,
        added: u64,
        added_extra: usize,
    ) {
        let mut live = self.gauges.live.bytes() as u64;
        let mut cold = self.gauges.cold.bytes() as u64;
        let mut live_c = self.gauges.live_closures;
        let mut cold_c = self.gauges.cold_closures;
        if let Some(old) = prev {
            let old_extra = old.built.closure_extra_bytes;
            if old.cold.cold_since != 0 {
                cold = cold.saturating_sub(old_bytes);
                cold_c = cold_c.saturating_sub(old_extra);
            } else {
                live = live.saturating_sub(old_bytes);
                live_c = live_c.saturating_sub(old_extra);
            }
        }
        self.gauges.set(live.saturating_add(added), cold);
        self.gauges
            .set_closures(live_c.saturating_add(added_extra), cold_c);
        self.gauges.set_tables(self.table_and_scratch_bytes());
    }

    #[cold]
    #[inline(never)]
    pub(super) fn keep_since_full_scan(&mut self, args: FullScanArgs, budget: ColdBudget) -> bool {
        let FullScanArgs { effective_since, epoch, now_s, gauges_on, before } = args;
        let ColdBudget {
            grace,
            max_cold,
            max_cold_bytes,
            vrow_max_entries,
            vrow_max_bytes,
            default_budget,
        } = budget;
        self.retention.counters_exact = false;
        self.retention.reset_touch_window();
        let mut wheel = if default_budget {
            take_cleared_wheel(&mut self.retention.cold_wheel)
        } else {
            self.retention.cold_wheel = None;
            None
        };
        let mut shared_rc = if default_budget {
            take_cleared_shared_rc(&mut self.retention.shared_rc)
        } else {
            self.retention.shared_rc = rune_core::HashMap::default();
            rune_core::HashMap::default()
        };
        let mut has_future_cold = false;
        let mut rc_overflow = false;
        let mut live_count = 0usize;
        let mut dropped_tags = std::mem::take(&mut self.dropped_virtual_rows);
        let mut live_bytes = 0u64;
        let mut live_closures = 0usize;
        let mut cold_closures = 0usize;
        let mut view_cold_count = 0usize;
        let mut view_cold_bytes = 0u64;
        let mut vrow_cold_count = 0usize;
        let mut vrow_cold_bytes = 0u64;
        let mut oversized_ids: Option<rune_core::HashSet<EntryKey>> = None;
        let mut retain_entry = |e: &mut Entry| -> bool {
            if e.pass >= effective_since {
                if e.cold.cold_since != 0 {
                    e.clear_cold_state();
                } else {
                    super::super::cold_age::clear(e);
                }
                live_count += 1;
                if gauges_on {
                    let b = entry_cold_bytes(e);
                    live_bytes = live_bytes.saturating_add(b);
                    live_closures = live_closures.saturating_add(e.built.closure_extra_bytes);
                    if default_budget
                        && !rc_overflow
                        && entry_has_shared_rc(e)
                        && !record_shared_rc_map(
                            &mut shared_rc,
                            e.id.clone(),
                            b,
                            false,
                            e.virtual_row,
                        )
                    {
                        rc_overflow = true;
                    }
                }
                return true;
            }
            let bytes = match classify_cold_entry(
                e,
                epoch,
                now_s,
                grace,
                max_cold,
                max_cold_bytes,
                vrow_max_entries,
                vrow_max_bytes,
                Some(&dropped_tags),
            ) {
                ColdOutcome::Keep(bytes) => bytes,
                ColdOutcome::Drop => return false,
                ColdOutcome::DropOversized => {
                    oversized_ids
                        .get_or_insert_with(Default::default)
                        .insert(e.id.clone());
                    return false;
                }
            };
            if e.virtual_row != 0 {
                vrow_cold_count += 1;
                vrow_cold_bytes = vrow_cold_bytes.saturating_add(bytes);
            } else {
                view_cold_count += 1;
                view_cold_bytes = view_cold_bytes.saturating_add(bytes);
            }
            if default_budget {
                if e.cold.cold_since > epoch {
                    has_future_cold = true;
                } else if !has_future_cold {
                    push_cold_wheel(&mut wheel, e.cold.cold_since, e.id.clone());
                }
                if !rc_overflow
                    && entry_has_shared_rc(e)
                    && !record_shared_rc_map(
                        &mut shared_rc,
                        e.id.clone(),
                        bytes,
                        true,
                        e.virtual_row,
                    )
                {
                    rc_overflow = true;
                }
            }
            if gauges_on {
                cold_closures = cold_closures.saturating_add(e.built.closure_extra_bytes);
            }
            true
        };
        let retained_index = &mut self.retained_index;
        let mut retain_and_unindex = |e: &mut Entry| -> bool {
            let keep = retain_entry(e);
            if !keep && e.cold.retained_region != 0 {
                remove_retained_key(retained_index, e.cold.retained_region, &e.id);
            }
            keep
        };
        self.entries.retain(|_, e| retain_and_unindex(e));
        self.digest_entries.retain(|_, e| retain_and_unindex(e));
        dropped_tags.clear_and_shrink();
        self.dropped_virtual_rows = dropped_tags;

        let had_oversized = oversized_ids.is_some();
        if let Some(dropped) = oversized_ids {
            self.cascade_evict_oversized(
                dropped,
                &mut view_cold_count,
                &mut view_cold_bytes,
                &mut vrow_cold_count,
                &mut vrow_cold_bytes,
                gauges_on,
                &mut cold_closures,
            );
        }
        let mut evicted_cold = false;
        if vrow_cold_count > vrow_max_entries || vrow_cold_bytes > vrow_max_bytes {
            evicted_cold = true;
            self.evict_cold_virtual_rows(
                &mut vrow_cold_count,
                &mut vrow_cold_bytes,
                vrow_max_entries,
                vrow_max_bytes,
            );
        }
        if view_cold_count > max_cold || view_cold_bytes > max_cold_bytes {
            evicted_cold = true;
            self.evict_cold_slru(
                &mut view_cold_count,
                &mut view_cold_bytes,
                max_cold,
                max_cold_bytes,
            );
        }
        if (had_oversized || evicted_cold) && !shared_rc.is_empty() {
            rc_overflow = true;
        }
        if default_budget && !has_future_cold && !rc_overflow && effective_since > 0 {
            self.retention.cold_wheel = wheel;
            self.retention.shared_rc = shared_rc;
            self.retention.wheel_last_epoch = epoch;
            self.retention.live_count = live_count;
            self.retention.view_cold_count = view_cold_count;
            self.retention.view_cold_bytes = view_cold_bytes;
            self.retention.vrow_cold_count = vrow_cold_count;
            self.retention.vrow_cold_bytes = vrow_cold_bytes;
            self.retention.counters_exact = true;
        } else {
            self.retention.cold_wheel = None;
            self.retention.shared_rc = rune_core::HashMap::default();
        }
        let dropped_any = self.entries.len() + self.digest_entries.len() < before;
        self.dead_built_ids.clear();
        if gauges_on {
            let total_cold_bytes = view_cold_bytes.saturating_add(vrow_cold_bytes);
            self.gauges.set(live_bytes, total_cold_bytes);
            if evicted_cold {
                self.sync_closure_gauges();
            } else {
                self.gauges.set_closures(live_closures, cold_closures);
            }
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
        dropped_any
    }

    #[cold]
    #[inline(never)]
    pub(super) fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap { v.shrink_to(cap); }
        }
        fn clear_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            shrink_vec(v, floor);
        }
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
            let cap = m.len().saturating_add(m.len() / 4).max(floor);
            if m.capacity() > rune_core::hash_usable_cap(cap) { m.shrink_to(cap); }
        }
        shrink_map(&mut self.entries, 64);
        shrink_map(&mut self.digest_entries, 64);
        clear_vec(&mut self.nested_scratch, 32);
        clear_vec(&mut self.cold_evict_scratch, 32);
        self.id_scratch.clear();
        if self.id_scratch.capacity() > 256 { self.id_scratch.shrink_to(256); }
        self.pure_counts.clear();
        shrink_map(&mut self.pure_counts, 32);
        self.dead_built_ids.clear();
        if self.dead_built_ids.capacity() > 64 { self.dead_built_ids.shrink_to(64); }
        self.retained_index.retain(|_, keys| !keys.is_empty());
        for keys in self.retained_index.values_mut() {
            let cap = keys.len().saturating_add(keys.len() / 4);
            if keys.capacity() > rune_core::hash_usable_cap(cap) {
                keys.shrink_to(cap);
            }
        }
        shrink_map(&mut self.retained_index, 0);
        if self.retained_keep_pass == 0 {
            clear_vec(&mut self.retained_dirty, 0);
        }
        self.dropped_virtual_rows.clear_and_shrink();
        let mut shrank_cold = false;
        let track_on = self.retention.counters_exact;
        for e in self.entries.values_mut().chain(self.digest_entries.values_mut()) {
            let is_cold = track_on && e.cold.cold_since != 0;
            if let Some(r) = e.reads.get_mut_if_some() {
                let before = if is_cold { reads_heap_bytes(r) } else { 0 };
                r.shrink_to_fit();
                if is_cold && reads_heap_bytes(r) != before {
                    shrank_cold = true;
                }
            }
            if let Some(c) = e.cold.get_mut_if_some()
                && c.nested.capacity() > c.nested.len()
            {
                let before = c.nested.capacity();
                c.nested.shrink_to_fit();
                if is_cold && c.nested.capacity() != before {
                    shrank_cold = true;
                }
            }
        }
        if shrank_cold || (track_on && !self.retention.shared_rc.is_empty()) {
            self.retention.invalidate();
        } else {
            self.retention.shrink_sparse();
        }
        self.sync_gauges();
    }
}
