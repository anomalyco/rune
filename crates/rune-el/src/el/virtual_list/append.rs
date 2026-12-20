//! Append-only fast path and scroll-offset / nested-viewport helpers for [`VirtualList`].

use super::*;

impl VirtualList {
    /// Attempts the `El::virtual_rows_append_only` fast path when `count > logical_item_count()`
    /// and `self.keys` is non-empty: checks the existing prefix (including captured Frame-0
    /// bootstrap probes when unhydrated) with [`Self::mismatch_before_append`] (warning once in
    /// debug builds on a broken promise), hydrates any unhydrated Frame-0 prefix before reading
    /// `logical_item_count()..count`, and delegates to [`Self::append_row_keys`]. Returns `None`
    /// to fall back to the full path.
    #[doc(hidden)] pub fn try_append_rows(
        &mut self,
        path: &str,
        rows: &crate::el::virtual_rows::RowSource,
        state: crate::states::StatesRef<'_>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<(RowKey, f64)>> {
        let logical_len = self.logical_item_count();
        if self.keys.is_empty() || rows.count <= logical_len {
            return None;
        }
        if self.keys.len() < logical_len
            && self
                .prefix_bootstrap
                .as_ref()
                .and_then(|p| p.append_probes.as_ref())
                .is_none()
        {
            return None;
        }
        if let Some((i, expected, got)) = self.mismatch_before_append(rows, state) {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::virtual_rows_append_broken(
                path,
                self.append_source,
                i,
                expected.as_str(),
                &got,
            );
            let _ = (path, i, expected, got);
            return None;
        }
        if self.keys.len() < logical_len {
            let prefix_born = self.born.front().copied().unwrap_or(commit);
            let tail = rows.collect_keys_range(state, self.keys.len()..logical_len);
            self.append_row_keys_inner(tail, prefix_born, offset, false)?;
            self.prefix_bootstrap = None;
        }
        let new = rows.collect_keys_range(state, logical_len..rows.count);
        self.append_row_keys_inner(new, commit, offset, true)
    }

    /// Attempts the `O(drop_front + added + log N)` evicted-front append fast path for a 1D
    /// `El::virtual_rows_append_only` list when the caller's `(stream_id, evicted)` cursor
    /// advanced by `drop_front` (`drop_front < logical_item_count()`) and the list is already
    /// fully hydrated (optional active `known`, `estimates`, or `row_no_anchor` layers still shift
    /// linearly). When transitioning out of `PrefixBootstrap`
    /// (`self.keys.len() < self.logical_item_count()`), the first eviction performs a one-time
    /// `O(logical_len)` hydration of the surviving unhydrated tail (matching
    /// [`Self::try_append_rows`]), appends default extents for the unhydrated tail before
    /// capturing the pre-eviction viewport anchor so scroll jumps past the loaded prefix retain
    /// their anchor (including when `drop_front >= self.keys.len()`), and every subsequent
    /// evicting append on the hydrated list runs in `O(drop_front + added + log N)`.
    ///
    /// Probes shifted surviving keys (`O(1)` in release, plus mounted surviving rows in debug;
    /// when `drop_front >= self.keys.len()`, requires at least one captured bootstrap probe in
    /// `drop_front..logical_len`) and checks that `new_keys` (including any unhydrated
    /// `PrefixBootstrap` slice) contains no internal duplicates and does not collide with any
    /// existing key in `self.keys` (including evicted `0..drop_front.min(self.keys.len())`) before
    /// calling `before_mutate` or mutating `self`. Returns `None` without modifying `self` when
    /// any check fails so the caller falls back to full rekeying (preserving row state and reorder
    /// anchoring on rotated/reused keys).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_evict_append_rows(
        &mut self,
        path: &str,
        rows: &crate::el::virtual_rows::RowSource,
        state: crate::states::StatesRef<'_>,
        drop_front: usize,
        commit: u64,
        offset: Option<f64>,
        has_height_callbacks: bool,
        before_mutate: impl FnOnce(&Self),
        mut on_dropped: impl FnMut(Option<&str>),
    ) -> Option<Option<(RowKey, f64)>> {
        let old_loaded = self.keys.len();
        let logical_len = self.logical_item_count();
        if self.grid_cols != 0 || old_loaded == 0 || drop_front == 0 || old_loaded > logical_len {
            return None;
        }
        let surviving = logical_len.checked_sub(drop_front).filter(|&s| s > 0)?;
        let new_len = rows.count;
        if new_len < surviving {
            return None;
        }
        if old_loaded < logical_len
            && self
                .prefix_bootstrap
                .as_ref()
                .and_then(|p| p.append_probes.as_ref())
                .is_none_or(|probes| {
                    drop_front >= old_loaded
                        && !probes.iter().any(|(pi, _)| (drop_front..logical_len).contains(pi))
                })
        {
            return None;
        }
        if let Some((i, expected, got)) =
            self.mismatch_before_evict_append(rows, state, drop_front, surviving)
        {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::virtual_rows_append_broken(
                path,
                self.append_source,
                i,
                expected.as_str(),
                &got,
            );
            let _ = (path, i, expected, got);
            return None;
        }
        let evicted_loaded = drop_front.min(old_loaded);
        let surviving_loaded = old_loaded - evicted_loaded;
        let unhydrated_old = logical_len - old_loaded;
        let hydrated_count = surviving - surviving_loaded;
        let appended_new = new_len - surviving;
        let new_keys = rows.collect_keys_range(state, surviving_loaded..new_len);
        let total_added = new_keys.len();
        debug_assert_eq!(total_added, hydrated_count + appended_new);
        if total_added == 1 {
            if self.index_of(&new_keys[0]).is_some() {
                return None;
            }
        } else if total_added > 1 {
            let mut seen = HashSet::with_capacity_and_hasher(total_added, Default::default());
            for k in &new_keys {
                if self.index_of(k).is_some() || !seen.insert(k.as_str()) {
                    return None;
                }
            }
        }
        before_mutate(self);
        if unhydrated_old > 0 {
            self.materialize_pending();
            self.extents.append_default(unhydrated_old);
        }
        let (anchor, held) = match offset {
            Some(o) => {
                let pad = self.pad_start_f64();
                let first_row = self.extents.first_ending_after_with_pad(pad, o);
                let limit = o + f64::from(self.viewport);
                let can_anchor = self.anchors_at(o);
                let mut anchor = None;
                let mut any_visible = false;
                for r in first_row.max(drop_front)..logical_len {
                    let row_start = pad + self.prefix(r);
                    if row_start.partial_cmp(&limit) != Some(std::cmp::Ordering::Less) {
                        break;
                    }
                    any_visible = true;
                    if !can_anchor {
                        break;
                    }
                    if !self.is_row_no_anchor(r) {
                        let key = if r < old_loaded {
                            self.keys[r].clone()
                        } else {
                            new_keys[(r - drop_front) - surviving_loaded].clone()
                        };
                        anchor = Some((key, row_start));
                        break;
                    }
                }
                (anchor, any_visible)
            }
            None => (None, true),
        };
        if evicted_loaded > crate::memo::retention::vrow::MAX_DROPPED_VIRTUAL_TAGS {
            on_dropped(None);
        } else {
            for k in self.keys.iter().take(evicted_loaded) {
                on_dropped(Some(k.as_str()));
            }
        }

        places::assert_row_count_fits_u32(new_len);
        let prefix_born = self.born.front().copied().unwrap_or(commit);
        if has_height_callbacks || !self.known.is_empty() || !self.estimates.is_empty() {
            self.materialize_pending();
            if !self.known.is_empty() {
                let drain_end = evicted_loaded.min(self.known.len());
                for k in self.known.drain(..drain_end) {
                    if k.is_some() {
                        self.heights_cache.known_count =
                            self.heights_cache.known_count.saturating_sub(1);
                    }
                }
                if self.heights_cache.known_count == 0 {
                    self.known = Vec::new();
                } else {
                    self.known.resize(new_len, OptExtent::NONE);
                }
            }
            if !self.estimates.is_empty() {
                let drain_end = evicted_loaded.min(self.estimates.len());
                for e in self.estimates.drain(..drain_end) {
                    if e.is_some() {
                        self.heights_cache.estimates_count =
                            self.heights_cache.estimates_count.saturating_sub(1);
                    }
                }
                if self.heights_cache.estimates_count == 0 {
                    self.estimates = Vec::new();
                } else {
                    self.estimates.resize(new_len, OptExtent::NONE);
                }
            }
        }
        self.heights_cache.clear_stamp();

        for _ in 0..evicted_loaded {
            if let Some(m) = self.measured.pop_front()
                && m.is_some()
            {
                self.heights_cache.measured_count =
                    self.heights_cache.measured_count.saturating_sub(1);
            }
        }
        self.measured.resize(new_len, OptExtent::NONE);

        for _ in 0..evicted_loaded {
            self.born.pop_front();
        }
        self.born.reserve(total_added);
        for _ in 0..hydrated_count {
            self.born.push_back(prefix_born);
        }
        for _ in 0..appended_new {
            self.born.push_back(commit);
        }

        if !self.row_no_anchor.is_empty() {
            let mut removed_any = false;
            let drain_end = evicted_loaded.min(self.row_no_anchor.len());
            for flag in self.row_no_anchor.drain(..drain_end) {
                removed_any |= flag;
            }
            self.row_no_anchor.resize(new_len, false);
            if removed_any && !self.row_no_anchor.iter().any(|&v| v) {
                self.row_no_anchor = Vec::new();
            }
        }

        self.extents.splice_default(0..drop_front, 0);
        if appended_new > 0 {
            if self.extents.has_stale() && has_height_callbacks {
                self.extents.append_stale(appended_new);
            } else {
                self.extents.append_default(appended_new);
            }
        }

        self.places.splice_range(&mut self.keys, 0..evicted_loaded, std::iter::empty());
        if total_added > 0 {
            self.places.reserve(total_added);
            self.keys.reserve(total_added);
            for key in new_keys {
                let index = self.keys.len();
                self.places.insert(&self.keys, &key, index);
                self.keys.push_back(key);
            }
        }
        self.finish_reconcile_if_clean();
        if new_len < old_loaded {
            splice::shrink_hysteresis_deque(&mut self.keys);
            splice::shrink_hysteresis_deque(&mut self.born);
            splice::shrink_hysteresis_deque(&mut self.measured);
            splice::shrink_hysteresis(&mut self.known);
            splice::shrink_hysteresis(&mut self.estimates);
            splice::shrink_hysteresis(&mut self.row_no_anchor);
        }

        let r_start = self.range.start.min(old_loaded).saturating_sub(drop_front).min(new_len);
        let r_end = self.range.end.min(old_loaded).saturating_sub(drop_front).clamp(r_start, new_len);
        self.range = r_start..r_end;
        self.pinned_headers = self.pinned_headers.retain_map(|h| h.checked_sub(drop_front));
        self.prefix_bootstrap = None;
        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.keys_fresh = true;
        self.held = held;
        self.clear_reported_visible();
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = true;
        }
        debug_assert_eq!(self.keys.len(), new_len);
        debug_assert_eq!(self.extents.len(), new_len);
        debug_assert_eq!(self.born.len(), new_len);
        debug_assert_eq!(self.measured.len(), new_len);
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
        Some(anchor)
    }

    fn mismatch_before_evict_append(
        &self,
        rows: &crate::el::virtual_rows::RowSource,
        state: crate::states::StatesRef<'_>,
        drop_front: usize,
        surviving: usize,
    ) -> Option<(usize, RowKey, String)> {
        let loaded = self.keys.len();
        let probes = self
            .prefix_bootstrap
            .as_ref()
            .filter(|p| loaded < p.total_items)
            .and_then(|p| p.append_probes.as_deref());
        if let Some(probes) = probes {
            let mut prev = if drop_front < loaded {
                if let Some(got) = rows.key_mismatch(state, 0, self.keys[drop_front].as_str()) {
                    return Some((0, self.keys[drop_front].clone(), got));
                }
                0usize
            } else {
                usize::MAX
            };
            for (probe_i, expected) in probes {
                let Some(new_i) = probe_i.checked_sub(drop_front).filter(|&i| i < surviving) else {
                    continue;
                };
                if new_i == prev { continue; }
                prev = new_i;
                if let Some(got) = rows.key_mismatch(state, new_i, expected.as_str()) {
                    return Some((new_i, expected.clone(), got));
                }
            }
            debug_assert_ne!(prev, usize::MAX);
            #[cfg(debug_assertions)]
            if drop_front < loaded {
                let start = self.range.start.max(drop_front).min(loaded);
                let end = self.range.end.min(loaded);
                for old_i in start..end {
                    let new_i = old_i - drop_front;
                    if new_i == 0 || probes.iter().any(|(pi, _)| *pi == old_i) { continue; }
                    if let Some(got) = rows.key_mismatch(state, new_i, self.keys[old_i].as_str()) {
                        return Some((new_i, self.keys[old_i].clone(), got));
                    }
                }
            }
            return None;
        }
        let mut prev = usize::MAX;
        for new_i in [0, surviving / 2, surviving - 1] {
            if new_i == prev { continue; }
            prev = new_i;
            let expected = &self.keys[drop_front + new_i];
            if let Some(got) = rows.key_mismatch(state, new_i, expected.as_str()) {
                return Some((new_i, expected.clone(), got));
            }
        }
        #[cfg(debug_assertions)]
        {
            let start = self.range.start.max(drop_front).min(loaded);
            let end = self.range.end.min(loaded);
            for old_i in start..end {
                let new_i = old_i - drop_front;
                if new_i == 0 || new_i == surviving / 2 || new_i == surviving - 1 { continue; }
                let expected = &self.keys[old_i];
                if let Some(got) = rows.key_mismatch(state, new_i, expected.as_str()) {
                    return Some((new_i, expected.clone(), got));
                }
            }
        }
        None
    }

    /// Checks whether the existing rows still match `rows` before taking the append-only fast
    /// path. Always probes the start, midpoint and end of the logical row range (at most 3 calls,
    /// O(1), using captured [`PrefixBootstrap::append_probes`] while prefix-bootstrapped); debug
    /// builds also check the currently mounted window (`self.range`). Returns the first mismatched
    /// `(index, expected_key, actual_key)`, or `None` when every checked row matches.
    #[doc(hidden)] pub fn mismatch_before_append(
        &self,
        rows: &crate::el::virtual_rows::RowSource,
        state: crate::states::StatesRef<'_>,
    ) -> Option<(usize, RowKey, String)> {
        let len = self.keys.len();
        if len == 0 {
            return None;
        }
        let probes = self
            .prefix_bootstrap
            .as_ref()
            .filter(|p| len < p.total_items)
            .and_then(|p| p.append_probes.as_deref());
        if let Some(probes) = probes {
            if let Some(got) = rows.key_mismatch(state, 0, self.keys[0].as_str()) {
                return Some((0, self.keys[0].clone(), got));
            }
            let mut prev = 0usize;
            for (i, expected) in probes {
                if *i == prev { continue; }
                prev = *i;
                if let Some(got) = rows.key_mismatch(state, *i, expected.as_str()) {
                    return Some((*i, expected.clone(), got));
                }
            }
            #[cfg(debug_assertions)]
            {
                let start = self.range.start.min(len);
                let end = self.range.end.min(len);
                for i in start..end {
                    if i == 0 || i == probes[0].0 || i == probes[1].0 { continue; }
                    if let Some(got) = rows.key_mismatch(state, i, self.keys[i].as_str()) {
                        return Some((i, self.keys[i].clone(), got));
                    }
                }
            }
            return None;
        }
        let mut prev = usize::MAX;
        for i in [0, len / 2, len - 1] {
            if i == prev { continue; }
            prev = i;
            if let Some(got) = rows.key_mismatch(state, i, self.keys[i].as_str()) {
                return Some((i, self.keys[i].clone(), got));
            }
        }
        #[cfg(debug_assertions)]
        {
            let start = self.range.start.min(len);
            let end = self.range.end.min(len);
            for i in start..end {
                if i == 0 || i == len / 2 || i == len - 1 { continue; }
                if let Some(got) = rows.key_mismatch(state, i, self.keys[i].as_str()) {
                    return Some((i, self.keys[i].clone(), got));
                }
            }
        }
        None
    }

    #[cfg(any(test, feature = "test-helpers"))]
    pub fn append_keys(
        &mut self,
        new: Vec<String>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<(RowKey, f64)>> {
        self.append_row_keys(new.into_iter().map(RowKey::from).collect(), commit, offset)
    }

    /// Appends `new` rows after the current ones in O(`new.len()`), keeping every existing row's
    /// index, measured height and birth commit. Returns `None`, changing nothing, when any new
    /// key duplicates an existing row or another new key (the caller then falls back to
    /// [`Self::set_keys_deduping`]). Otherwise returns `Some(anchor)`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[doc(hidden)] pub fn append_row_keys(
        &mut self,
        new: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<(RowKey, f64)>> {
        self.append_row_keys_inner(new, commit, offset, true)
    }

    fn append_row_keys_inner(
        &mut self,
        new: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        mark_append_only: bool,
    ) -> Option<Option<(RowKey, f64)>> {
        let vp = f64::from(self.viewport);
        if new.is_empty() {
            return Some(
                offset
                    .filter(|&o| self.anchors_at(o))
                    .and_then(|o| self.first_visible(o, |_| true))
                    .filter(|(_, top)| offset.is_some_and(|o| *top < o + vp)),
            );
        }
        if new.len() == 1 {
            if self.index_of(&new[0]).is_some() {
                return None;
            }
        } else {
            let mut seen = HashSet::with_capacity_and_hasher(new.len(), Default::default());
            for k in &new {
                if self.index_of(k).is_some() || !seen.insert(k.as_str()) {
                    return None;
                }
            }
        }
        let anchor = offset
            .filter(|&o| self.anchors_at(o))
            .and_then(|o| self.first_visible(o, |_| true))
            .filter(|(_, top)| offset.is_some_and(|o| *top < o + vp));
        let held = offset.is_none_or(|o| anchor.is_some() || self.any_visible_in_viewport(o, |_| true));
        let prev_len = self.keys.len();
        let prev_rows = self.measured.len();
        let added = new.len();
        places::assert_row_count_fits_u32(prev_len.saturating_add(added));
        let partial_grid_row = self.grid_cols > 0
            && prev_rows > 0
            && !self.is_grid_full_row(prev_len - 1)
            && self.row_item_range(prev_rows - 1).len() < self.grid_cols;
        let new_row_map = if self.grid_cols > 0 && self.grid_full_rows.is_some() {
            Some(GridRowMap::build(prev_len + added, self.grid_cols, self.grid_full_rows.as_deref()))
        } else {
            None
        };
        let added_rows = if let Some(ref map) = new_row_map {
            map.row_count(prev_len + added, self.grid_cols).saturating_sub(prev_rows)
        } else if self.grid_cols > 0 {
            (prev_len + added).div_ceil(self.grid_cols).saturating_sub(prev_rows)
        } else {
            added
        };
        let track_known = !self.known.is_empty();
        let track_estimates = !self.estimates.is_empty();
        let track_no_anchor = !self.row_no_anchor.is_empty();
        self.places.reserve(added);
        self.keys.reserve(added);
        self.measured.reserve(added_rows);
        if track_known { self.known.reserve(added_rows); }
        if track_estimates { self.estimates.reserve(added_rows); }
        if track_no_anchor { self.row_no_anchor.reserve(added); }
        self.born.reserve(added);
        for key in new {
            let index = self.keys.len();
            self.places.insert(&self.keys, &key, index);
            self.keys.push_back(key);
            if track_no_anchor { self.row_no_anchor.push(false); }
            self.born.push_back(commit);
        }
        if partial_grid_row {
            let last_row = prev_rows - 1;
            self.set_measured_slot(last_row, None);
            self.sync_row_extent(last_row);
            self.heights_cache.clear_stamp();
        }
        self.measured.resize(prev_rows + added_rows, OptExtent::NONE);
        if track_known { self.known.resize(prev_rows + added_rows, OptExtent::NONE); }
        if track_estimates { self.estimates.resize(prev_rows + added_rows, OptExtent::NONE); }
        if let Some(map) = new_row_map {
            self.grid_row_map = map;
        }
        if self.extents.has_stale() {
            self.extents.append_stale(added_rows);
        } else {
            self.extents.append_default(added_rows);
        }
        if self.grid_row_map.is_active() {
            for r in prev_rows..prev_rows + added_rows {
                if let Some(h) = self.grid_full_row_height(r) {
                    self.extents.set_extent(r, f64::from(h));
                }
            }
        }
        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.keys_fresh = true;
        self.held = held;
        self.clear_reported_visible();
        #[cfg(debug_assertions)]
        if mark_append_only {
            self.append_only_fast = true;
        }
        #[cfg(not(debug_assertions))]
        let _ = mark_append_only;
        Some(anchor)
    }

    /// Debug-only: warns once if a newly mounted existing row's key no longer matches what the
    /// list recorded before an `El::virtual_rows_append_only` fast path.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn check_append_row_key(
        &self,
        path: &str,
        i: usize,
        commit: u64,
        rows: &crate::el::virtual_rows::RowSource,
        state: crate::states::StatesRef<'_>,
    ) {
        if !self.append_only_fast || self.born[i] >= commit || self.shown.contains(self.keys[i].as_str()) {
            return;
        }
        if let Some(actual) = rows.key_mismatch(state, i, self.keys[i].as_str()) {
            crate::tooling::perf_warn::virtual_rows_append_broken(
                path, self.append_source, i, &self.keys[i], &actual,
            );
        }
    }

    /// The list's own scroll offset, and whether its window is pinned to its end, for its
    /// viewport scrolled to `scroll` (`pinned`: the viewport holds its end). A nested list, or a
    /// shared-viewport list with trailing content below it (`!sole_scroll_child && tail > 0.0`),
    /// is never pinned itself: it stands where the viewport's end leaves it.
    pub fn at(&self, scroll: f64, pinned: bool) -> (f64, bool) {
        let top = self.top;
        if !self.nested && (self.sole_scroll_child || self.tail <= 0.0) {
            return ((scroll - top).max(0.0), pinned);
        }
        let offset = if pinned {
            self.extent() + self.tail + f64::from(self.viewport_end_inset.max(0.0)) - f64::from(self.viewport)
        } else {
            scroll - top
        };
        (offset.max(0.0), false)
    }

    /// Whether a list at `(list_offset, list_pinned)` lies wholly above the viewport's start and
    /// can genuinely be scrolled past. Non-nested lists with `tail <= 0.0` (or sole scroll
    /// children) have no trailing content below them, so `list_offset >= self.extent()` is stale
    /// pre-clamp scroll offset rather than a passed list.
    #[inline]
    #[doc(hidden)] pub fn passes_at(&self, list_offset: f64, list_pinned: bool) -> bool {
        !list_pinned && (self.nested || (!self.sole_scroll_child && self.tail > 0.0)) && list_offset >= self.extent()
    }

    /// [`VirtualList::at`], noting whether a nested or shared-viewport list lies wholly above the
    /// viewport's top and so anchors nothing (`select`, `hold` and the commits that anchor the
    /// reader).
    pub fn locate(&mut self, scroll: f64, pinned: bool) -> (f64, bool) {
        let at = self.at(scroll, pinned);
        self.passed = self.passes_at(at.0, at.1);
        at
    }

    /// Whether the list is nested or shares its viewport and lies wholly above the viewport's top,
    /// so it anchors nothing and unmounts once scrolled past overscan ([`VirtualList::locate`]).
    pub fn passed(&self) -> bool {
        self.passed
    }

    #[inline]
    #[doc(hidden)] pub fn set_passed(&mut self, passed: bool) {
        self.passed = passed;
    }

    /// Row `row`'s `(start, end)` bounds (including `pad_start`, excluding trailing gap) relative
    /// to `viewport_origin` in list coordinates, subtracting the origin in `f64` before casting to
    /// local `f32` paint/layout coordinates so sub-pixel and `1 pt` spans stay distinct past 2^24.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn row_local_span(&self, row: usize, viewport_origin: f64) -> (f32, f32) {
        let pad = f64::from(self.pad_start());
        let start = (pad + self.prefix(row) - viewport_origin) as f32;
        let end = (pad + self.row_end(row.saturating_add(1)) - viewport_origin) as f32;
        (start, end)
    }

    /// Exact `f64` rounding residual lost when projecting `pad_start + before_f64` and
    /// `pad_end + after_f64` to `f32` layout padding once cumulative offsets reach 2^24 pt
    /// (`0.0` below 2^24 pt).
    #[inline]
    #[doc(hidden)] pub fn padding_rounding_residual(&self) -> f64 {
        const F32_INT_LIMIT: f64 = 16_777_216.0;
        let start_f64 = f64::from(self.pad_start()) + self.before_f64;
        let end_f64 = f64::from(self.pad_end()) + self.after_f64;
        if start_f64 < F32_INT_LIMIT && end_f64 < F32_INT_LIMIT {
            return 0.0;
        }
        (start_f64 - f64::from(self.pad_start() + self.before))
            + (end_f64 - f64::from(self.pad_end() + self.after))
    }

    /// First anchor-eligible visible item's raw key and viewport-relative offset
    /// (`self.top + row_start - scroll_offset`, negative when partially scrolled off the start
    /// edge) for a viewport scrolled to `scroll_offset` along this list's axis.
    ///
    /// Stops once rows start at or past `scroll_offset + self.viewport` and skips
    /// `El::no_scroll_anchor` rows, matching [`Self::first_visible`].
    #[doc(hidden)] pub fn scroll_anchor(&self, scroll_offset: f64) -> Option<(String, f32)> {
        self.scroll_anchor_wide(scroll_offset)
            .map(|a| {
                let rel = a.viewport_relative_start() as f32;
                (a.key, rel)
            })
            .filter(|(_, rel)| *rel < self.viewport)
    }
}
