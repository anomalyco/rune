//! Applied-window membership, retaining allocations for rows that stay mounted.
use super::*;

impl VirtualList {
    /// Records the applied window, keeping the keys and table allocation for rows that stay.
    /// Compare by key, not by range: a reorder or replacement can keep the same indices.
    pub(crate) fn commit_mounted(&mut self) {
        let mut shown = std::mem::take(&mut self.shown);
        shown.retain(|key| self.index_of(key).is_some_and(|i| self.is_mounted(i)));
        let capacity = (self.range.len().saturating_add(1).saturating_mul(4)).max(64);
        if shown.capacity() > capacity { shown.shrink_to(capacity); }
        for i in self.mounted_indices() {
            let key = &self.keys[i];
            if !shown.contains(key) { shown.insert(key.clone()); }
        }
        self.shown = shown;
        self.mounted = self.indexed.then(|| Mounted::of(self));
        self.heights_cache.commit_restored();
    }

    /// Scrubs all live-mount, closure, element, `Pixels` and scroll-anchor references before
    /// parking this table in `RecentVirtuals`, keeping only reusable `keys`, `places`,
    /// `measured`, `known`, `estimates`, `extents`, `row_no_anchor`, `born` and
    /// `heights_cache`.
    pub(crate) fn prepare_for_park(&mut self) {
        self.keys_fresh = false;
        self.held = false;
        self.entering.clear();
        self.range = 0..0;
        self.before = 0.0;
        self.after = 0.0;
        self.before_f64 = 0.0;
        self.after_f64 = 0.0;
        self.sole_scroll_child = false;
        self.layout_origin = 0.0;
        self.tail_omitted = 0.0;
        self.grid_measured_width = None;
        self.set_pos = None;
        self.eager_set_items = None;
        self.shown.clear();
        self.drawn.clear();
        self.focused_row = None;
        self.selection = Default::default();
        self.selected_row = None;
        self.reveal_selected = None;
        self.viewport = 0.0;
        self.top = 0.0;
        self.tail = 0.0;
        self.passed = false;
        self.sticky_headers = None;
        self.pinned_header = None;
        self.anchor = None;
        self.anchor_offset = None;
        self.reported_visible = None;
        self.mounted = None;
        self.row_reads = Default::default();
        self.heights_cache.drop_reconcile_callbacks();
        self.heights_cache.commit_restored();
    }
}
