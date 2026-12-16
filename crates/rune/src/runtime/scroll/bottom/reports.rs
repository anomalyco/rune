//! Threshold resolution and frame-end observer reporting (`on_at_bottom`, `on_far_from_bottom`,
//! `on_scroll_tail_gap`, `on_near_top`) for scroll viewports.

use super::*;

impl RuntimeCore {
    /// Resolves the point distance threshold above the scroll viewport's bottom for
    /// `El::on_far_from_bottom*` / `El::on_scroll_tail_gap*`.
    pub(in crate::runtime) fn far_from_bottom_threshold(
        &self,
        viewport_idx: usize,
        min: f32,
        basis: &crate::el::FarFromBottomBasis,
    ) -> f32 {
        let n = &self.tree.nodes[viewport_idx];
        match basis {
            crate::el::FarFromBottomBasis::Viewport => min.max(n.local.h),
            crate::el::FarFromBottomBasis::Frame(k) => {
                let mut tall = n.local.h;
                let mut cur = viewport_idx;
                let mut limit = self.tree.nodes.len();
                while limit > 0 {
                    limit -= 1;
                    let next = commit::portal::portal_owner_index(&self.tree, cur)
                        .or_else(|| self.tree.nodes[cur].parent());
                    let Some(p) = next else { break };
                    if self.tree.nodes[p].key.as_deref() == Some(k.as_ref()) {
                        tall = self.tree.nodes[p].local.h;
                        break;
                    }
                    cur = p;
                }
                min.max(tall)
            }
            crate::el::FarFromBottomBasis::Fixed => min.max(0.0),
        }
    }

    /// Queues `on_at_bottom` and `on_far_from_bottom` for viewports whose state changed this
    /// frame.
    #[inline]
    pub(in crate::runtime) fn report_at_bottom(&mut self) {
        if self.node_lists().at_bottom.is_empty() {
            return;
        }
        self.report_at_bottom_cold();
    }

    #[cold]
    #[inline(never)]
    fn report_at_bottom_cold(&mut self) {
        let lists = self.node_lists();
        for &i in &lists.at_bottom {
            let n = &self.tree.nodes[i];
            let Some(h) = n
                .handlers
                .get()
                .filter(|h| h.on_at_bottom.is_some() || h.on_far_from_bottom.is_some())
            else {
                continue;
            };
            if n.hidden() || self.subtree_exiting(i) {
                continue;
            }
            let threshold = h
                .on_far_from_bottom
                .as_ref()
                .map(|(min, basis, _)| self.far_from_bottom_threshold(i, *min, basis));
            let n = &self.tree.nodes[i];
            let Some(h) = n.handlers.get() else { continue };
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else {
                continue;
            };
            if h.on_at_bottom.is_some() {
                let at = st.offset >= st.max - AT_BOTTOM;
                if st.at_bottom != Some(at) {
                    st.at_bottom = Some(at);
                    self.frame
                        .queue
                        .push(Action::AtBottom(n.path.to_string(), at));
                }
            }
            if let Some(threshold) = threshold {
                let end = st.laid().map_or(st.max, |end| end.min(st.max));
                let far = end - st.offset > f64::from(threshold);
                if st.far_from_bottom != Some(far) {
                    st.far_from_bottom = Some(far);
                    self.frame
                        .queue
                        .push(Action::FarFromBottom(n.path.to_string(), far));
                }
            }
        }
    }

    /// Queues `on_near_top` for viewports whose top-proximity state changed this frame.
    #[inline]
    pub(in crate::runtime) fn report_near_top(&mut self) {
        if self.node_lists().at_bottom.is_empty() {
            return;
        }
        self.report_near_top_cold();
    }

    #[cold]
    #[inline(never)]
    fn report_near_top_cold(&mut self) {
        let lists = self.node_lists();
        for &i in &lists.at_bottom {
            let n = &self.tree.nodes[i];
            let Some((threshold, _)) = n.handlers.get().and_then(|h| h.on_near_top.as_ref()) else {
                continue;
            };
            if n.hidden() || self.subtree_exiting(i) {
                continue;
            }
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else {
                continue;
            };
            let near = st.offset < f64::from(threshold.max(0.0));
            if st.near_top != Some(near) {
                st.near_top = Some(near);
                self.frame
                    .queue
                    .push(Action::NearTop(n.path.to_string(), near));
            }
        }
    }

    /// Whether the scroll viewport keyed `key` (or the one containing it) shows its bottom,
    /// as of the last frame.
    pub fn scroll_at_bottom(&self, key: &str) -> Option<bool> {
        let i = self.scroll_viewport(key)?;
        self.scroll.at_bottom(self.tree.nodes[i].id)
    }

    /// Whether the vertical scroll viewport keyed `key` (or the nearest one containing it) is
    /// currently following its content's bottom (`stick_bottom` pinned), as of the last frame.
    pub fn scroll_pinned(&self, key: &str) -> Option<bool> {
        let i = self.scroll_viewport(key)?;
        self.scroll
            .scrolls
            .get(&self.tree.nodes[i].id)
            .map(|st| st.pinned())
    }
}
