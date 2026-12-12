//! Checking one dirty [`RetainedRegion`](crate::RetainedRegion) for an isolated splice: its
//! host container is still mounted under an unbroken parent chain, holds no host-level
//! blockers (focus, IME, scrolling, growth, sticky positioning, virtual lists, text,
//! portals, extra static children, or `on_path`), contains no nested regions or interior
//! blockers (focus/IME, portals, anchored overlays, matched geometry, or unscrolled virtual
//! lists relying on an exterior scrollport — interior scroll viewports, sticky headers, growth
//! stacks, scrolled virtual lists, and `virtual_items` are spliceable), and overlaps no other
//! plan.
use super::eligibility::{has_interior_scrollport, node_subtree_spliceable, path_eq_or_under};
use super::*;

impl Measurement<'_> {
    /// The splice plan for mounted region `region_id` against the last commit's `old_len` nodes
    /// and the `plans` already made, or why the whole commit falls back to a full rebuild.
    pub(super) fn plan_splice(
        &self,
        region_id: u64,
        old_len: usize,
        plans: &[SplicePlan],
    ) -> Result<SplicePlan, RetainedFallbackReason> {
        let Some(entry) = self.retained.mounted.get(&region_id) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        if entry.duplicate_in_pass {
            return Err(RetainedFallbackReason::DuplicateRegion);
        }
        if entry.had_static_children || entry.had_on_path {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        let Some(&node_id) = self.path_ids.get(entry.path.as_str()) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        let Some(&old_idx) = self.node_index.get(&node_id) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        let Some(container) = self.nodes.get(old_idx) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        if old_idx == 0
            || container.id != node_id
            || container.path != entry.path
            || container.is_moved_stub()
        {
            return Err(RetainedFallbackReason::ParentMissing);
        }
        // Verify unbroken parent chain up to root 0.
        let mut cur = old_idx;
        while cur > 0 {
            let Some(p) = self.nodes[cur].parent() else {
                return Err(RetainedFallbackReason::ParentMissing);
            };
            if p >= cur || self.nodes[p].is_moved_stub() {
                return Err(RetainedFallbackReason::ParentMissing);
            }
            cur = p;
        }
        let direct_in_growth = container.in_row() == RowLayout::Free
            && container.parent().is_some_and(|p| self.nodes[p].growth.is_some());
        if direct_in_growth
            || container.hidden()
            || container.scroll.is_some()
            || container.growth.is_some()
            || container.sticky.is_some()
            || container.virtual_list()
            || container.virtual_items()
            || container.has_portal_state()
            || container.text().is_some()
            || container.input.is_some()
            || container.is_secure()
            || !relayout::reusable(container)
        {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        if self
            .focused
            .is_some_and(|f| path_eq_or_under(f, &entry.path))
            || self
                .virtual_inputs
                .keys()
                .any(|p| path_eq_or_under(p, &entry.path))
        {
            return Err(RetainedFallbackReason::FocusOrIme);
        }
        let mut subtree_end = old_idx + 1;
        while subtree_end < old_len
            && self.nodes[subtree_end].parent().is_some_and(|p| p >= old_idx)
        {
            subtree_end += 1;
        }
        for (offset, n) in self.nodes[old_idx + 1..subtree_end].iter().enumerate() {
            if self.retained.path_to_id.contains_key(n.path.as_str()) {
                return Err(RetainedFallbackReason::NestedRetained);
            }
            if !node_subtree_spliceable(n) {
                let reason = if n.input.is_some() || n.ime_cursor() {
                    RetainedFallbackReason::FocusOrIme
                } else {
                    RetainedFallbackReason::UnsupportedSubtree
                };
                return Err(reason);
            }
            if n.virtual_list() {
                let idx = old_idx + 1 + offset;
                let interior_scroll = has_interior_scrollport(self.nodes, old_idx, idx)
                    && self.virtuals.get(n.path.as_str()).is_some_and(|v| {
                        v.scroll_path != entry.path
                            && path_eq_or_under(&v.scroll_path, &entry.path)
                    });
                if !interior_scroll {
                    return Err(RetainedFallbackReason::UnsupportedSubtree);
                }
            }
        }
        if plans
            .iter()
            .any(|p| old_idx < p.subtree_end && p.old_idx < subtree_end)
        {
            return Err(RetainedFallbackReason::NestedRetained);
        }
        Ok(SplicePlan {
            id: region_id,
            path: entry.path.clone(),
            old_idx,
            subtree_end,
            new_idx: 0,
            new_subtree_end: 0,
            dirty: false,
            provided: entry.provided.clone(),
            builder: entry.builder.clone(),
            child: None,
            window_size_read: cx::WindowSizeRead::NONE,
            windowed_virtuals: Vec::new(),
            #[cfg(debug_assertions)]
            snapshot: Vec::new(),
        })
    }
}
