//! Append-only fast path and scroll-offset / nested-viewport helpers for [`VirtualList`].

use super::*;

impl VirtualList {
    /// Attempts the `El::virtual_rows_append_only` fast path when `count > self.keys.len()` and
    /// `self.keys` is non-empty: checks the existing prefix with [`Self::mismatch_before_append`]
    /// (warning once in debug builds on a broken promise), reads only `self.keys.len()..count`,
    /// and delegates to [`Self::append_keys`]. Returns `None` to fall back to the full path.
    pub(crate) fn try_append_rows<'a>(
        &mut self,
        path: &str,
        count: usize,
        commit: u64,
        offset: Option<f64>,
        mut key_at: impl FnMut(usize) -> std::borrow::Cow<'a, str>,
    ) -> Option<Option<(String, f64)>> {
        if self.keys.is_empty() || count <= self.keys.len() {
            return None;
        }
        if let Some((i, got)) = self.mismatch_before_append(&mut key_at) {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::virtual_rows_append_broken(path, self.append_source, i, &self.keys[i], &got);
            let _ = (path, i, got);
            return None;
        }
        let new = (self.keys.len()..count).map(|i| key_at(i).into_owned()).collect();
        self.append_keys(new, commit, offset)
    }

    /// Checks whether the existing rows still match `key_at` before taking the append-only fast
    /// path. Always probes the start, midpoint and end of `self.keys` (at most 3 calls, O(1));
    /// debug builds also check the currently mounted window (`self.range`). Returns the first
    /// mismatched `(index, actual_key)`, or `None` when every checked row matches.
    pub(crate) fn mismatch_before_append<'a>(
        &self,
        mut key_at: impl FnMut(usize) -> std::borrow::Cow<'a, str>,
    ) -> Option<(usize, String)> {
        let len = self.keys.len();
        if len == 0 {
            return None;
        }
        let mut prev = usize::MAX;
        for i in [0, len / 2, len - 1] {
            if i == prev { continue; }
            prev = i;
            let got = key_at(i);
            if got.as_ref() != self.keys[i] {
                return Some((i, got.into_owned()));
            }
        }
        #[cfg(debug_assertions)]
        {
            let start = self.range.start.min(len);
            let end = self.range.end.min(len);
            for i in start..end {
                if i == 0 || i == len / 2 || i == len - 1 { continue; }
                let got = key_at(i);
                if got.as_ref() != self.keys[i] {
                    return Some((i, got.into_owned()));
                }
            }
        }
        None
    }

    /// Appends `new` rows after the current ones in O(`new.len()`), keeping every existing row's
    /// index, measured height and birth commit. Returns `None`, changing nothing, when any new
    /// key duplicates an existing row or another new key (the caller then falls back to
    /// [`Self::set_keys`]). Otherwise returns `Some(anchor)`, matching [`Self::set_keys`].
    pub fn append_keys(
        &mut self,
        new: Vec<String>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<(String, f64)>> {
        let vp = f64::from(self.viewport);
        if new.is_empty() {
            return Some(
                offset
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
            .and_then(|o| self.first_visible(o, |_| true))
            .filter(|(_, top)| offset.is_some_and(|o| *top < o + vp));
        let held = offset.is_none_or(|o| anchor.is_some() || self.any_visible_in_viewport(o, |_| true));
        let prev_len = self.keys.len();
        let prev_rows = self.row_heights.len();
        let added = new.len();
        let partial_grid_row = self.grid_cols > 0 && prev_len % self.grid_cols != 0;
        let sums_fresh = !partial_grid_row
            && !self.sums_stale.get()
            && self.sums.borrow().len() == prev_rows + 1;
        let added_rows = if self.grid_cols > 0 {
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
        self.row_heights.reserve(added_rows);
        if sums_fresh {
            let mut sums = self.sums.borrow_mut();
            sums.reserve(added_rows);
            let mut y = sums.last().copied().unwrap_or(0.0);
            let step = f64::from(self.estimate) + f64::from(self.gap);
            for _ in 0..added_rows {
                y += step;
                sums.push(y);
            }
        } else {
            self.sums_stale.set(true);
        }
        for key in new {
            let index = self.keys.len();
            self.places.insert(&self.keys, &key, index);
            self.keys.push(key);
            if track_no_anchor { self.row_no_anchor.push(false); }
            self.born.push(commit);
        }
        if partial_grid_row {
            let last_row = prev_rows - 1;
            self.measured[last_row] = None;
            self.row_heights[last_row] = self.fallback_height(last_row);
            self.sums_stale.set(true);
            self.heights_cache.clear_stamp();
        }
        for _ in 0..added_rows {
            self.measured.push(None);
            if track_known { self.known.push(None); }
            if track_estimates { self.estimates.push(None); }
            self.row_heights.push(self.estimate);
        }
        self.keys_fresh = true;
        self.held = held;
        self.reported_visible = None;
        #[cfg(debug_assertions)]
        { self.append_only_fast = true; }
        Some(anchor)
    }

    /// Debug-only: warns once if a newly mounted existing row's key no longer matches what the
    /// list recorded before an `El::virtual_rows_append_only` fast path.
    #[cfg(debug_assertions)]
    pub(crate) fn check_append_row_key<'a>(
        &self,
        path: &str,
        i: usize,
        commit: u64,
        key_at: impl FnOnce(usize) -> std::borrow::Cow<'a, str>,
    ) {
        if !self.append_only_fast || self.born[i] >= commit || self.shown.contains(&self.keys[i]) {
            return;
        }
        let actual = key_at(i);
        if actual.as_ref() != self.keys[i] {
            crate::tooling::perf_warn::virtual_rows_append_broken(
                path, self.append_source, i, &self.keys[i], actual.as_ref(),
            );
        }
    }

    /// The list's own scroll offset, and whether its window is pinned to its end, for its
    /// viewport scrolled to `scroll` (`pinned`: the viewport holds its end). A nested list
    /// is never pinned itself: it stands where the viewport's end leaves it.
    pub fn at(&self, scroll: f64, pinned: bool) -> (f64, bool) {
        let top = f64::from(self.top);
        if !self.nested {
            return ((scroll - top).max(0.0), pinned);
        }
        let offset = if pinned {
            self.extent() + f64::from(self.tail) - f64::from(self.viewport)
        } else {
            scroll - top
        };
        (offset.max(0.0), false)
    }

    /// [`VirtualList::at`], noting whether a nested list lies wholly above the viewport's top
    /// and so anchors nothing (`select`, `hold` and the commits that anchor the reader).
    pub fn locate(&mut self, scroll: f64, pinned: bool) -> (f64, bool) {
        let at = self.at(scroll, pinned);
        self.passed = self.nested && at.0 >= self.extent();
        at
    }

    /// Whether the list is nested and wholly above the viewport's top, so it anchors nothing
    /// ([`VirtualList::locate`]).
    pub fn passed(&self) -> bool {
        self.passed
    }

    /// Row `row`'s `(start, end)` bounds (including `pad_start`, excluding trailing gap) relative
    /// to `viewport_origin` in list coordinates, subtracting the origin in `f64` before casting to
    /// local `f32` paint/layout coordinates so sub-pixel and `1 pt` spans stay distinct past 2^24.
    #[inline]
    pub(crate) fn row_local_span(&self, row: usize, viewport_origin: f64) -> (f32, f32) {
        let pad = f64::from(self.pad_start());
        let start = (pad + self.prefix(row) - viewport_origin) as f32;
        let end = (pad + self.row_end(row.saturating_add(1)) - viewport_origin) as f32;
        (start, end)
    }

    /// Exact `f64` rounding residual lost when projecting `pad_start + before_f64` and
    /// `pad_end + after_f64` to `f32` layout padding once cumulative offsets reach 2^24 pt
    /// (`0.0` below 2^24 pt).
    #[inline]
    pub(crate) fn padding_rounding_residual(&self) -> f64 {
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
    pub(crate) fn scroll_anchor(&self, scroll_offset: f64) -> Option<(String, f32)> {
        if self.no_anchor || !scroll_offset.is_finite() || !(self.viewport > 0.0) {
            return None;
        }
        let top = f64::from(self.top);
        let list_offset = (scroll_offset - top).max(0.0);
        let limit = scroll_offset + f64::from(self.viewport) - top;
        if !(limit > list_offset) {
            return None;
        }
        let (pad, gap) = (f64::from(self.pad_start()), f64::from(self.gap));
        let found = {
            let sums = self.sums();
            let rows = self.row_count();
            let first_row = sums[1..].partition_point(|&s| pad + (s - gap) <= list_offset);
            let cols = self.grid_cols.max(1);
            (first_row..rows)
                .take_while(|&r| pad + sums[r] < limit)
                .find_map(|r| {
                    let lo = r * cols;
                    let hi = (lo + cols).min(self.keys.len());
                    (lo..hi).find(|&i| !self.is_row_no_anchor(i)).map(|i| (r, i))
                })
        };
        let (r, i) = found?;
        let (rel, _) = self.row_local_span(r, scroll_offset - top);
        (rel < self.viewport).then(|| (self.keys[i].clone(), rel))
    }
}
