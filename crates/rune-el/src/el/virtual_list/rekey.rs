//! Replacing a [`VirtualList`]'s rows: keys that stay carry their measured, known and estimated
//! extents, birth commit and anchor exclusion; new keys are born at the commit.

use super::{GridRowMap, OptExtent, Places, RowExtentIndex, RowKey, VirtualList, extent_index};

impl VirtualList {
    /// Replaces the rows. Keys that stay keep their measured height and birth; new ones are born
    /// at `commit`. Returns the first row visible at `offset` (when given) that stays, with its
    /// top before the change, to anchor the reader to: none when no row in view stays.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn set_keys(&mut self, keys: Vec<String>, commit: u64, offset: Option<f64>) -> Option<(RowKey, f64)> {
        let keys = keys.into_iter().map(RowKey::from).collect();
        let (anchor, renamed) = self.set_keys_deduping(keys, commit, offset, false);
        assert!(renamed.is_empty(), "virtual row keys must be unique");
        anchor
    }

    /// Replaces the rows while deduplicating repeated keys in place (`key#dup1`, `key#dup2`, ...)
    /// and building `Places` in a single pass. Skips empty-list probes on initial load, tracks
    /// order equality and reorder membership inline, and bounds anchor lookup to the viewport.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn set_keys_deduping(
        &mut self,
        keys: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
    ) -> (Option<(RowKey, f64)>, Vec<(usize, String)>) {
        self.set_keys_deduping_notifying(keys, commit, offset, skip_anchor_on_reorder, |_| {})
    }

    /// Like [`Self::set_keys_deduping`], calling `on_dropped(Some(key))` for each removed key up
    /// to [`crate::memo::retention::vrow::MAX_DROPPED_VIRTUAL_TAGS`], or `on_dropped(None)` once
    /// and stopping early if more than that many keys are removed in one rekey.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn set_keys_deduping_notifying(
        &mut self,
        mut keys: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
        mut on_dropped: impl FnMut(Option<&str>),
    ) -> (Option<(RowKey, f64)>, Vec<(usize, String)>) {
        let n = keys.len();
        let grid_cols = self.grid_cols;
        let new_row_map = GridRowMap::build(n, grid_cols, self.grid_full_rows.as_deref());
        let row_len = new_row_map.row_count(n, grid_cols);
        if self.keys.is_empty() {
            let (places, renamed) = Places::from_keys_deduping(&mut keys);
            if n > 0 { self.keys_fresh = true; self.held = false; }
            let mut extents = RowExtentIndex::with_gap(row_len, f64::from(self.estimate), f64::from(self.gap));
            new_row_map.apply_heights(&mut extents);
            self.finish_rekey(keys, places, vec![OptExtent::NONE; row_len], Vec::new(), Vec::new(), Vec::new(), vec![commit; n], extents, new_row_map);
            return (None, renamed);
        }
        self.materialize_pending();
        let mut places = Places::with_capacity(n);
        let (track_known, track_est, track_no_anchor) = (grid_cols == 0 && !self.known.is_empty(), grid_cols == 0 && !self.estimates.is_empty(), !self.row_no_anchor.is_empty());
        let (mut born, mut extents_builder, mut measured, mut known, mut estimates, mut row_no_anchor) = (
            Vec::with_capacity(n),
            extent_index::ExtentBuilder::new(),
            if grid_cols == 0 { Vec::with_capacity(n) } else { Vec::new() },
            if track_known { Vec::with_capacity(n) } else { Vec::new() },
            if track_est { Vec::with_capacity(n) } else { Vec::new() },
            if track_no_anchor { Vec::with_capacity(n) } else { Vec::new() },
        );
        let (mut all_existed, mut same_order, mut any_stayed) = (n == self.keys.len(), n == self.keys.len(), false);
        let mut dups = Vec::new();
        for (idx, key) in keys.iter().enumerate() {
            let hash = Places::hash(key);
            if !places.insert_or_dup(&keys, key, hash, idx) { dups.push(idx); continue; }
            if !dups.is_empty() { continue; }
            self.carry_row(idx, self.places.get_hashed(&self.keys, key, hash), commit, &mut born, &mut extents_builder, &mut measured, track_known.then_some(&mut known), track_est.then_some(&mut estimates), track_no_anchor.then_some(&mut row_no_anchor), &mut all_existed, &mut same_order, &mut any_stayed);
        }
        let renamed = if dups.is_empty() {
            Vec::new()
        } else {
            let renamed = places.finish_deduping(&mut keys, &dups, Places::hash);
            born.clear(); extents_builder.clear(); measured.clear(); known.clear(); estimates.clear(); row_no_anchor.clear();
            all_existed = n == self.keys.len(); same_order = all_existed; any_stayed = false;
            for (idx, key) in keys.iter().enumerate() {
                self.carry_row(idx, self.index_of(key), commit, &mut born, &mut extents_builder, &mut measured, track_known.then_some(&mut known), track_est.then_some(&mut estimates), track_no_anchor.then_some(&mut row_no_anchor), &mut all_existed, &mut same_order, &mut any_stayed);
            }
            renamed
        };
        if !known.iter().any(|k| k.is_some()) { known = Vec::new(); }
        if !estimates.iter().any(|e| e.is_some()) { estimates = Vec::new(); }
        if !row_no_anchor.iter().any(|&v| v) { row_no_anchor = Vec::new(); }
        let effective_offset = (!(skip_anchor_on_reorder && all_existed)).then_some(offset).flatten();
        // A change that keeps none of the rows in view (a filter) leaves nothing to hold.
        let anchor = if any_stayed {
            effective_offset
                .filter(|&o| self.anchors_at(o))
                .and_then(|o| self.first_visible_in_viewport(o, |k| places.get(&keys, k).is_some()))
        } else { None };
        if !same_order {
            self.keys_fresh = true;
            self.held = if let Some(o) = effective_offset {
                anchor.is_some() || (any_stayed && self.any_visible_in_viewport(o, |k| places.get(&keys, k).is_some()))
            } else {
                any_stayed
            };
        }
        let extents = if grid_cols > 0 {
            measured = vec![OptExtent::NONE; row_len];
            known = Vec::new();
            estimates = Vec::new();
            let mut extents = RowExtentIndex::with_gap(row_len, f64::from(self.estimate), f64::from(self.gap));
            new_row_map.apply_heights(&mut extents);
            extents
        } else {
            extents_builder.finish(f64::from(self.estimate), f64::from(self.gap))
        };
        if !(all_existed && renamed.is_empty() && n == self.keys.len()) {
            let mut dropped = 0usize;
            for old_key in &self.keys {
                if places.get(&keys, old_key.as_str()).is_none() {
                    if dropped >= crate::memo::retention::vrow::MAX_DROPPED_VIRTUAL_TAGS {
                        on_dropped(None);
                        break;
                    }
                    on_dropped(Some(old_key.as_str()));
                    dropped += 1;
                }
            }
        }
        self.finish_rekey(keys, places, measured, known, estimates, row_no_anchor, born, extents, new_row_map);
        (anchor, renamed)
    }

    #[allow(clippy::too_many_arguments)]
    fn carry_row(
        &self, idx: usize, old: Option<usize>, commit: u64,
        born: &mut Vec<u64>, extents: &mut extent_index::ExtentBuilder, measured: &mut Vec<OptExtent>, known: Option<&mut Vec<OptExtent>>, estimates: Option<&mut Vec<OptExtent>>, row_no_anchor: Option<&mut Vec<bool>>,
        all_existed: &mut bool, same_order: &mut bool, any_stayed: &mut bool,
    ) {
        match old {
            Some(i) => {
                *any_stayed = true; *same_order &= i == idx;
                born.push(self.born[i]);
                if self.grid_cols == 0 {
                    let m = self.measured[i];
                    let k = self.known.get(i).copied().unwrap_or(OptExtent::NONE);
                    let e = self.estimates.get(i).copied().unwrap_or(OptExtent::NONE);
                    extents.push(m.to_option().or_else(|| k.to_option()).or_else(|| e.to_option()).map(f64::from));
                    measured.push(m);
                    if let Some(ks) = known { ks.push(k); }
                    if let Some(es) = estimates { es.push(e); }
                }
                if let Some(flags) = row_no_anchor { flags.push(self.is_row_no_anchor(i)); }
            }
            None => {
                *all_existed = false; *same_order = false;
                born.push(commit);
                if self.grid_cols == 0 {
                    extents.push(None);
                    measured.push(OptExtent::NONE);
                    if let Some(ks) = known { ks.push(OptExtent::NONE); }
                    if let Some(es) = estimates { es.push(OptExtent::NONE); }
                }
                if let Some(flags) = row_no_anchor { flags.push(false); }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_rekey(&mut self, keys: Vec<RowKey>, places: Places, measured: Vec<OptExtent>, known: Vec<OptExtent>, estimates: Vec<OptExtent>, row_no_anchor: Vec<bool>, born: Vec<u64>, mut extents: RowExtentIndex, grid_row_map: GridRowMap) {
        extents.advance_extents_gen_from(self.extents.extents_gen());
        self.places = places;
        self.measured = std::collections::VecDeque::from(measured);
        self.known = known;
        self.estimates = estimates;
        self.row_no_anchor = row_no_anchor;
        self.born = std::collections::VecDeque::from(born);
        self.keys = std::collections::VecDeque::from(keys);
        self.extents = extents;
        self.grid_row_map = grid_row_map;
        self.keys_gen = self.keys_gen.wrapping_add(1); self.layout_gen = self.layout_gen.wrapping_add(1);
        self.heights_cache.clear_stamp(); self.heights_cache.clear_reconcile(); self.recount_height_layers(); self.clear_reported_visible();
        #[cfg(debug_assertions)]
        { self.append_only_fast = false; }
    }
}
