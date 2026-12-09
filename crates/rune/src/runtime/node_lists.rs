//! The few nodes each frame's scans visit, listed once per tree: scroll viewports, the elements
//! watching their layout, drawn rect, visibility, rows or scroll offset, and live bindings. A
//! frame at 120 Hz would otherwise walk every node once per scan to find them. The lists answer
//! only while the commit, `TreeState::nodes_gen`, node count and buffer they were made from
//! hold, as the key index does (`key_index.rs`), and `TreeState::nodes_replaced` forgets them.
//!
//! Also here: finding the node at a path through `path_ids` and `node_index` rather than a scan.

use super::*;

/// Indices into `TreeState::nodes`, in tree order, of the nodes each scan visits.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::runtime) struct NodeLists {
    /// Scroll viewports (`El::scroll`).
    pub(in crate::runtime) scrolls: Vec<usize>,
    pub(in crate::runtime) on_layout: Vec<usize>,
    pub(in crate::runtime) on_screen_layout: Vec<usize>,
    pub(in crate::runtime) on_drawn_layout: Vec<usize>,
    /// Elements with `El::drawn_rect_into`: what `write_drawn_rects` updates.
    pub(in crate::runtime) drawn_rect: Vec<usize>,
    pub(in crate::runtime) on_visible: Vec<usize>,
    pub(in crate::runtime) on_visible_rows: Vec<usize>,
    pub(in crate::runtime) on_scroll_offset: Vec<usize>,
    /// `El::on_at_bottom` or `El::on_far_from_bottom`.
    pub(in crate::runtime) at_bottom: Vec<usize>,
    /// Live text or live bindings: what `latch_live` reads.
    pub(in crate::runtime) live: Vec<usize>,
    /// Scroll viewports with active `El::scroll_snap_type` or `El::on_scroll_snap`.
    pub(in crate::runtime) scroll_snaps: Vec<usize>,
}

impl NodeLists {
    pub(in crate::runtime) fn of(nodes: &[Node]) -> Self {
        let mut lists = Self::default();
        lists.fill(nodes);
        lists
    }

    #[cfg(test)]
    fn lists(&self) -> [&Vec<usize>; 11] {
        let Self { scrolls, on_layout, on_screen_layout, on_drawn_layout, drawn_rect, on_visible, on_visible_rows, on_scroll_offset, at_bottom, live, scroll_snaps } = self;
        [scrolls, on_layout, on_screen_layout, on_drawn_layout, on_visible, on_visible_rows, on_scroll_offset, at_bottom, live, scroll_snaps, drawn_rect]
    }

    fn lists_mut(&mut self) -> [&mut Vec<usize>; 11] {
        let Self { scrolls, on_layout, on_screen_layout, on_drawn_layout, drawn_rect, on_visible, on_visible_rows, on_scroll_offset, at_bottom, live, scroll_snaps } = self;
        [scrolls, on_layout, on_screen_layout, on_drawn_layout, on_visible, on_visible_rows, on_scroll_offset, at_bottom, live, scroll_snaps, drawn_rect]
    }

    /// Each node, with the lists it belongs in, in the order of [`Self::lists`].
    fn sort(nodes: &[Node], mut put: impl FnMut(usize, usize)) {
        for (i, n) in nodes.iter().enumerate() {
            if n.scroll.is_some() {
                put(0, i);
                if n.cold.get().and_then(|c| c.scroll_snap.as_deref()).is_some_and(|s| s.snap_type.is_active())
                    || n.handlers.get().is_some_and(|h| h.on_scroll_snap.is_some())
                {
                    put(9, i);
                }
            }
            if let Some(h) = n.handlers.get() {
                if h.on_layout.is_some() { put(1, i); }
                if h.on_screen_layout.is_some() { put(2, i); }
                if h.on_drawn_layout.is_some() { put(3, i); }
                if h.drawn_rect.is_some() { put(10, i); }
                if h.on_visible.is_some() || h.on_intersection.is_some() { put(4, i); }
                if h.on_visible_rows.is_some() { put(5, i); }
                if h.on_scroll_offset.is_some() { put(6, i); }
                if h.on_at_bottom.is_some() || h.on_far_from_bottom.is_some() { put(7, i); }
            }
            if n.text().is_some_and(|t| t.cold.live.is_some())
                || n.cold.get().is_some_and(|c| !c.live.is_empty())
                || n.vis.cold.get().is_some_and(|v| {
                    v.shader.as_ref().is_some_and(|s| s.has_live())
                        || v.shape_builder.as_ref().is_some_and(|sb| sb.is_active())
                })
            { put(8, i); }
        }
    }

    fn fill(&mut self, nodes: &[Node]) {
        let mut lists = self.lists_mut();
        for list in &mut lists { list.clear(); }
        Self::sort(nodes, |k, i| lists[k].push(i));
    }

    /// Whether these are the lists of `nodes`, found without allocating (a test counting a
    /// frame's allocations runs this check too).
    #[cfg(test)]
    fn describe(&self, nodes: &[Node]) -> bool {
        let lists = self.lists();
        let mut next = [0usize; 11];
        let mut same = true;
        Self::sort(nodes, |k, i| {
            same &= lists[k].get(next[k]) == Some(&i);
            next[k] += 1;
        });
        same && lists.iter().zip(next).all(|(list, n)| list.len() == n)
    }
}

/// The nodes a list was made from: commit, nodes generation, count and buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
struct MadeFrom {
    commit: u64,
    nodes_gen: u64,
    len: usize,
    at: *const Node,
}

/// The lists of the current nodes, while they hold.
#[derive(Default)]
pub(in crate::runtime) struct KeptLists {
    /// None until a frame asks for them, and after `rest`: a runtime keeping none allocates
    /// nothing. Some whenever `made` is.
    lists: Option<Rc<NodeLists>>,
    made: Option<MadeFrom>,
}

impl KeptLists {
    /// The nodes changed under the same commit.
    pub(in crate::runtime) fn forget(&mut self) {
        self.made = None;
    }

    /// Lets the lists go. Allocates nothing, however often it runs.
    pub(in crate::runtime) fn rest(&mut self) {
        self.lists = None;
        self.made = None;
    }
}

impl types::TreeState {
    /// The lists of `self.nodes` as of `commit`, made again when the nodes changed.
    pub(in crate::runtime) fn node_lists(&mut self, commit: u64) -> Rc<NodeLists> {
        let made = MadeFrom { commit, nodes_gen: self.nodes_gen(), len: self.nodes.len(), at: self.nodes.as_ptr() };
        let kept = &mut self.lists;
        let fresh = kept.made == Some(made);
        let lists = kept.lists.get_or_insert_with(Rc::default);
        if !fresh {
            match Rc::get_mut(lists) {
                Some(lists) => lists.fill(&self.nodes),
                None => *lists = Rc::new(NodeLists::of(&self.nodes)),
            }
            kept.made = Some(made);
        }
        #[cfg(test)]
        assert!(lists.describe(&self.nodes), "the kept node lists are out of step with the nodes");
        Rc::clone(lists)
    }

    /// The first node at `path` that `keep` takes, as a scan from the first node finds it, but
    /// through `path_ids` and `node_index` when they name a node at `path`. A path `path_ids`
    /// doesn't hold has no node: every node's id comes from it, and it forgets a path only once
    /// no node has its id. An index that misses (mid-commit, when it already describes the next
    /// tree) falls back to the scan.
    pub(in crate::runtime) fn find_path(&self, path: &str, keep: impl Fn(usize) -> bool) -> Option<usize> {
        let scan = || self.nodes.iter().enumerate().position(|(i, n)| n.path == path && keep(i));
        let found = self.path_ids.get(path).and_then(|id| {
            self.node_index.get(id).copied()
                .filter(|&i| self.nodes.get(i).is_some_and(|n| n.path == path) && keep(i))
                .or_else(scan)
        });
        #[cfg(test)]
        assert_eq!(found, scan(), "finding {path:?} through its id differs from a scan");
        found
    }
}

impl RuntimeCore {
    /// The lists of the current nodes (see the module docs).
    #[inline]
    pub(in crate::runtime) fn node_lists(&mut self) -> Rc<NodeLists> {
        self.tree.node_lists(self.commit.commit_gen())
    }
}

#[cfg(test)]
#[path = "node_lists_tests.rs"]
mod tests;
