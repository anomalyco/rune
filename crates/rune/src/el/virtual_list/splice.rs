//! Incremental contiguous-range rekeying for [`VirtualList`] when a bounded prefix/suffix edit
//! (insert, prepend, delete, or small window reorder) touches `<= 25%` of keys.

#![forbid(unsafe_code)]

use std::ops::Range;

use super::{OptExtent, RowKey, VirtualList};
use crate::runtime::HashSet;

/// Releases excessive spare capacity after large deletions with 4×/2× hysteresis.
#[inline]
fn shrink_hysteresis<T>(v: &mut Vec<T>) {
    let len = v.len();
    if v.capacity() > 256 && v.capacity() > len.saturating_mul(4) {
        v.shrink_to(len.saturating_mul(2).max(256));
    }
}

impl VirtualList {
    /// Applies a bounded contiguous splice `old_range -> new_keys` on a non-grid list with exact
    /// parity to [`Self::set_keys_deduping`] (preserving `born`, `measured`, `known`, `estimates`,
    /// `row_no_anchor`, `extents`, `anchor`, `keys_fresh`, and `held`), while avoiding a full
    /// `O(N)` key collection, hash-table rebuild, and extent-tree rebuild.
    ///
    /// Calls `on_dropped` for each key removed from `old_range` that does not reappear in
    /// `new_keys`. Returns `None` without mutating `self` when `new_keys` contains duplicates
    /// (against itself or surviving prefix/suffix keys) or when the list is a 2D grid or empty,
    /// letting the caller fall back to [`Self::set_keys_deduping`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_splice_rekey(
        &mut self,
        old_range: Range<usize>,
        new_keys: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
        mut on_dropped: impl FnMut(&str),
    ) -> Option<Option<(String, f64)>> {
        let old_len = self.keys.len();
        if self.grid_cols > 0
            || old_len == 0
            || old_range.start > old_range.end
            || old_range.end > old_len
            || (old_range.start == 0 && old_range.end == old_len)
        {
            return None;
        }
        let old_mid = old_range.len();
        let new_mid = new_keys.len();

        // Pre-validate uniqueness before calling `materialize_pending()` or mutating `self`.
        if new_mid == 1 {
            if self
                .index_of(&new_keys[0])
                .is_some_and(|i| !old_range.contains(&i))
            {
                return None;
            }
        } else if new_mid > 1 {
            let mut seen = HashSet::with_capacity_and_hasher(new_mid, Default::default());
            for k in &new_keys {
                if !seen.insert(k.as_str())
                    || self.index_of(k).is_some_and(|i| !old_range.contains(&i))
                {
                    return None;
                }
            }
        }

        self.materialize_pending();

        let track_known = !self.known.is_empty();
        let track_est = !self.estimates.is_empty();
        let track_no_anchor = !self.row_no_anchor.is_empty();
        let mut mid_born = Vec::with_capacity(new_mid);
        let mut mid_measured = Vec::with_capacity(new_mid);
        let mut mid_known = if track_known { Vec::with_capacity(new_mid) } else { Vec::new() };
        let mut mid_estimates = if track_est { Vec::with_capacity(new_mid) } else { Vec::new() };
        let mut mid_no_anchor =
            if track_no_anchor { Vec::with_capacity(new_mid) } else { Vec::new() };
        let mut mid_extents = Vec::with_capacity(new_mid);
        let mut any_mid_extent = false;
        let mut all_existed = new_mid == old_mid;
        let mut same_order = new_mid == old_mid;

        for (k, key) in new_keys.iter().enumerate() {
            match self.index_of(key) {
                Some(old_i) => {
                    same_order &= old_i == old_range.start + k;
                    mid_born.push(self.born[old_i]);
                    let m = self.measured[old_i];
                    let kn = self.known.get(old_i).copied().unwrap_or(OptExtent::NONE);
                    let es = self.estimates.get(old_i).copied().unwrap_or(OptExtent::NONE);
                    let ext = m
                        .to_option()
                        .or_else(|| kn.to_option())
                        .or_else(|| es.to_option())
                        .map(f64::from);
                    any_mid_extent |= ext.is_some();
                    mid_extents.push(ext);
                    mid_measured.push(m);
                    if track_known {
                        mid_known.push(kn);
                    }
                    if track_est {
                        mid_estimates.push(es);
                    }
                    if track_no_anchor {
                        mid_no_anchor.push(self.is_row_no_anchor(old_i));
                    }
                }
                None => {
                    all_existed = false;
                    same_order = false;
                    mid_born.push(commit);
                    mid_extents.push(None);
                    mid_measured.push(OptExtent::NONE);
                    if track_known {
                        mid_known.push(OptExtent::NONE);
                    }
                    if track_est {
                        mid_estimates.push(OptExtent::NONE);
                    }
                    if track_no_anchor {
                        mid_no_anchor.push(false);
                    }
                }
            }
        }

        // Compute anchor, `held`, and dropped keys in an inner scope so borrows of `self` and
        // `new_keys` end cleanly before mutating `self` and moving `new_keys`.
        let (anchor, held) = {
            let new_seen: Option<HashSet<&str>> = (new_mid > 8).then(|| {
                let mut set = HashSet::with_capacity_and_hasher(new_mid, Default::default());
                for k in &new_keys {
                    set.insert(k.as_str());
                }
                set
            });
            let in_new = |k: &str| -> bool {
                if new_mid == 0 {
                    false
                } else if let Some(ref set) = new_seen {
                    set.contains(k)
                } else {
                    new_keys.iter().any(|nk| nk.as_bytes() == k.as_bytes())
                }
            };
            // At least one prefix or suffix row survives (`old_range != 0..old_len`), so
            // `any_stayed` is guaranteed true.
            let survives = |k: &str| -> bool {
                match self.index_of(k) {
                    Some(i) if !old_range.contains(&i) => true,
                    _ => in_new(k),
                }
            };
            let effective_offset = (!(skip_anchor_on_reorder && all_existed))
                .then_some(offset)
                .flatten();
            let anchor = if !self.no_anchor {
                effective_offset.and_then(|o| self.first_visible_in_viewport(o, &survives))
            } else {
                None
            };
            let held = if !same_order {
                if let Some(o) = effective_offset {
                    anchor.is_some() || self.any_visible_in_viewport(o, &survives)
                } else {
                    true
                }
            } else {
                self.held
            };
            for old_key in &self.keys[old_range.clone()] {
                if !in_new(old_key.as_str()) {
                    on_dropped(old_key.as_str());
                }
            }
            (anchor, held)
        };

        if !same_order {
            self.keys_fresh = true;
            self.held = held;
        }

        let removed_known =
            track_known && self.known[old_range.clone()].iter().any(OptExtent::is_some);
        let removed_est =
            track_est && self.estimates[old_range.clone()].iter().any(OptExtent::is_some);
        let removed_no_anchor =
            track_no_anchor && self.row_no_anchor[old_range.clone()].iter().any(|&v| v);

        if any_mid_extent {
            self.extents.replace_range_fresh(old_range.clone(), mid_extents);
        } else {
            self.extents.splice_default(old_range.clone(), new_mid);
        }
        self.born.splice(old_range.clone(), mid_born);
        self.measured.splice(old_range.clone(), mid_measured);
        if track_known {
            let kept_any_new = mid_known.iter().any(OptExtent::is_some);
            self.known.splice(old_range.clone(), mid_known);
            if removed_known && !kept_any_new && !self.known.iter().any(OptExtent::is_some) {
                self.known = Vec::new();
            }
        }
        if track_est {
            let kept_any_new = mid_estimates.iter().any(OptExtent::is_some);
            self.estimates.splice(old_range.clone(), mid_estimates);
            if removed_est && !kept_any_new && !self.estimates.iter().any(OptExtent::is_some) {
                self.estimates = Vec::new();
            }
        }
        if track_no_anchor {
            let kept_any_new = mid_no_anchor.iter().any(|&v| v);
            self.row_no_anchor.splice(old_range.clone(), mid_no_anchor);
            if removed_no_anchor
                && !kept_any_new
                && !self.row_no_anchor.iter().any(|&v| v)
            {
                self.row_no_anchor = Vec::new();
            }
        }
        self.places.splice_range(&mut self.keys, old_range, new_keys);

        if new_mid < old_mid {
            shrink_hysteresis(&mut self.keys);
            shrink_hysteresis(&mut self.born);
            shrink_hysteresis(&mut self.measured);
            shrink_hysteresis(&mut self.known);
            shrink_hysteresis(&mut self.estimates);
            shrink_hysteresis(&mut self.row_no_anchor);
        }

        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.heights_cache.clear_stamp();
        self.heights_cache.clear_reconcile();
        self.recount_height_layers();
        self.clear_reported_visible();
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = false;
        }
        Some(anchor)
    }
}