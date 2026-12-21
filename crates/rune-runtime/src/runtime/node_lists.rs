//! The few nodes each frame's scans visit, listed once per tree: scroll viewports, the elements
//! watching their layout, drawn rect, visibility, rows or scroll offset, and live bindings. A
//! frame at 120 Hz would otherwise walk every node once per scan to find them. The lists answer
//! only while the commit, `TreeState::nodes_gen`, node count and buffer they were made from
//! hold, as the key index does (`key_index.rs`), and `TreeState::nodes_replaced` forgets them.
//!
//! Also here: finding the node at a path through `path_ids` and `node_index` rather than a scan.

use std::cell::OnceCell;

use super::*;

/// Indices into `TreeState::nodes`, in tree order, of the nodes each scan visits.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct NodeLists {
    /// Scroll viewports (`El::scroll`).
    #[doc(hidden)] pub scrolls: Vec<usize>,
    #[doc(hidden)] pub on_layout: Vec<usize>,
    #[doc(hidden)] pub on_screen_layout: Vec<usize>,
    #[doc(hidden)] pub on_drawn_layout: Vec<usize>,
    /// Elements with `El::drawn_rect_into`: what `write_drawn_rects` updates.
    #[doc(hidden)] pub drawn_rect: Vec<usize>,
    /// Elements with `El::reveal_caret_into`: what `write_drawn_rects` updates.
    #[doc(hidden)] pub reveal_caret: Vec<usize>,
    #[doc(hidden)] pub on_visible: Vec<usize>,
    #[doc(hidden)] pub on_visible_rows: Vec<usize>,
    #[doc(hidden)] pub on_scroll_offset: Vec<usize>,
    #[doc(hidden)] pub on_scroll_offset_tx: Vec<usize>,
    /// `El::on_at_bottom` or `El::on_far_from_bottom`.
    #[doc(hidden)] pub at_bottom: Vec<usize>,
    /// Live text or live bindings: what `latch_live` reads.
    #[doc(hidden)] pub live: Vec<usize>,
    /// Scroll viewports with active `El::scroll_snap_type` or `El::on_scroll_snap`.
    #[doc(hidden)] pub scroll_snaps: Vec<usize>,
    /// Nodes with `El::group_motion`, `El::hover_group_shared`, or `El::group_scale`: what
    /// `fill_candidates` inspects offscreen instead of scanning `0..nodes.len()`.
    #[doc(hidden)] pub hover_group_members: Vec<usize>,
    /// All nodes with any live wake source (`live`, `Pixels`, shader textures, live shapes, or
    /// image pills): what `subscribe_live` visits instead of scanning `0..nodes.len()`.
    #[doc(hidden)] pub live_sources: Vec<usize>,
    /// Lazy cache of keyed or trace-named nodes (`n.key.is_some() || n.trace_name.is_some()`):
    /// populated on demand by [`Self::rewind_targets`] so commits pay no carry/copy cost while
    /// `Rewind` is inactive.
    rewind_targets: OnceCell<Vec<usize>>,
    /// Nodes participating in hover or press visual tracks or shadowing (`hover`, `hover_fill`,
    /// `hover_border`, `hover_radius`, `hover_brightness`, `hover_group`, `hover_alone`,
    /// `hover_group_shared`, `hover_scale`, `group_scale`, `group_motion`, `press`, `press_color`,
    /// `press_fill`, `press_border`, `press_brightness`, `press_scale`, `press_scale_inset`, or
    /// `press_offset`), in ascending node-index order.
    #[doc(hidden)] pub hover_or_press_nodes: Vec<usize>,
}

impl PartialEq for NodeLists {
    fn eq(&self, other: &Self) -> bool {
        self.lists() == other.lists()
    }
}

impl NodeLists {
    #[doc(hidden)] pub fn of(nodes: &[Node]) -> Self {
        let mut lists = Self::default();
        lists.fill(nodes);
        lists
    }

    #[doc(hidden)] pub fn lists(&self) -> [&Vec<usize>; 16] {
        let Self {
            scrolls,
            on_layout,
            on_screen_layout,
            on_drawn_layout,
            drawn_rect,
            reveal_caret,
            on_visible,
            on_visible_rows,
            on_scroll_offset,
            on_scroll_offset_tx,
            at_bottom,
            live,
            scroll_snaps,
            hover_group_members,
            live_sources,
            rewind_targets: _,
            hover_or_press_nodes,
        } = self;
        [
            scrolls,
            on_layout,
            on_screen_layout,
            on_drawn_layout,
            on_visible,
            on_visible_rows,
            on_scroll_offset,
            at_bottom,
            live,
            scroll_snaps,
            drawn_rect,
            reveal_caret,
            hover_group_members,
            live_sources,
            on_scroll_offset_tx,
            hover_or_press_nodes,
        ]
    }

    #[inline]
    fn clear_rewind_targets(&mut self) {
        if self.rewind_targets.get_mut().is_some() {
            self.rewind_targets = OnceCell::new();
        }
    }

    fn lists_mut(&mut self) -> [&mut Vec<usize>; 16] {
        // Every bulk mutating operation goes through `lists_mut` (`push_node` calls
        // `clear_rewind_targets` directly), so resetting here prevents a cached `rewind_targets`
        // slice from outliving the lists it matched.
        self.clear_rewind_targets();
        let Self {
            scrolls,
            on_layout,
            on_screen_layout,
            on_drawn_layout,
            drawn_rect,
            reveal_caret,
            on_visible,
            on_visible_rows,
            on_scroll_offset,
            on_scroll_offset_tx,
            at_bottom,
            live,
            scroll_snaps,
            hover_group_members,
            live_sources,
            rewind_targets: _,
            hover_or_press_nodes,
        } = self;
        [
            scrolls,
            on_layout,
            on_screen_layout,
            on_drawn_layout,
            on_visible,
            on_visible_rows,
            on_scroll_offset,
            at_bottom,
            live,
            scroll_snaps,
            drawn_rect,
            reveal_caret,
            hover_group_members,
            live_sources,
            on_scroll_offset_tx,
            hover_or_press_nodes,
        ]
    }

    /// Returns the indices into `nodes` (the slice these lists were built from), in ascending
    /// order, of keyed or trace-named nodes (`n.key.is_some() || n.trace_name.is_some()`).
    ///
    /// Populated and cached on first query so commits pay neither allocation nor carry/copy work
    /// while `Rewind` is inactive; any mutation of `self` clears the cache.
    #[inline]
    #[doc(hidden)] pub fn rewind_targets(&self, nodes: &[Node]) -> &[usize] {
        self.rewind_targets
            .get_or_init(|| Self::collect_rewind_targets(nodes))
            .as_slice()
    }

    #[cold]
    #[inline(never)]
    fn collect_rewind_targets(nodes: &[Node]) -> Vec<usize> {
        nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let is_target = n.key.is_some()
                    || n.cold
                        .get()
                        .and_then(|c| c.rare.get())
                        .is_some_and(|r| r.trace_name.is_some());
                is_target.then_some(i)
            })
            .collect()
    }

    // Bit positions match the slot order of `Self::lists`.
    const BIT_SCROLLS: u16 = 1 << 0;
    const BIT_ON_LAYOUT: u16 = 1 << 1;
    const BIT_ON_SCREEN_LAYOUT: u16 = 1 << 2;
    const BIT_ON_DRAWN_LAYOUT: u16 = 1 << 3;
    const BIT_ON_VISIBLE: u16 = 1 << 4;
    const BIT_ON_VISIBLE_ROWS: u16 = 1 << 5;
    const BIT_ON_SCROLL_OFFSET: u16 = 1 << 6;
    const BIT_AT_BOTTOM: u16 = 1 << 7;
    const BIT_LIVE: u16 = 1 << 8;
    const BIT_SCROLL_SNAPS: u16 = 1 << 9;
    const BIT_DRAWN_RECT: u16 = 1 << 10;
    const BIT_REVEAL_CARET: u16 = 1 << 11;
    const BIT_HOVER_GROUP_MEMBERS: u16 = 1 << 12;
    const BIT_LIVE_SOURCES: u16 = 1 << 13;
    const BIT_ON_SCROLL_OFFSET_TX: u16 = 1 << 14;
    const BIT_HOVER_OR_PRESS_NODES: u16 = 1 << 15;

    /// Classifies a single node into a bitmask of the lists it belongs in, matching the slot order
    /// of [`Self::lists`].
    #[inline]
    fn classify_mask(n: &Node) -> u16 {
        let cold_extra = n.cold.extra();
        let handlers = n.handlers.get();
        let vis_extra = n.vis.cold.extra_get();
        let mut mask = if n.vis_flags.hover_group() {
            Self::BIT_HOVER_OR_PRESS_NODES
        } else {
            0
        };
        if cold_extra.is_none() && handlers.is_none() && vis_extra.is_none() {
            return mask;
        }
        if let Some(ex) = cold_extra {
            if let Some(c) = ex.cold.get() {
                let is_scroll = c.scroll.is_some();
                if is_scroll {
                    mask |= Self::BIT_SCROLLS;
                }
                if let Some(r) = c.rare.get() {
                    if is_scroll
                        && r.scroll_snap
                            .as_deref()
                            .is_some_and(|s| s.snap_type.is_active())
                    {
                        mask |= Self::BIT_SCROLL_SNAPS;
                    }
                    if !r.live.is_empty() {
                        mask |= Self::BIT_LIVE | Self::BIT_LIVE_SOURCES;
                    }
                    if r.scroll_chrome.is_some() {
                        mask |= Self::BIT_ON_SCROLL_OFFSET;
                    }
                    if (mask & Self::BIT_HOVER_OR_PRESS_NODES) == 0
                        && !r.data.is_empty()
                        && crate::el::data::press_visual_extra(r.data.as_slice())
                            .is_some_and(|p| p.press_inset_bits.is_some())
                    {
                        mask |= Self::BIT_HOVER_OR_PRESS_NODES;
                    }
                }
            }
            if let Some(te) = ex
                .text
                .as_ref()
                .and_then(|nt| nt.spec.cold.get())
                .and_then(|tc| tc.rare.get())
                .and_then(|tr| tr.extra.get())
            {
                if te.live.is_some() {
                    mask |= Self::BIT_LIVE | Self::BIT_LIVE_SOURCES;
                } else if (mask & Self::BIT_LIVE_SOURCES) == 0
                    && te.pills.iter().any(crate::text::PillChip::has_image)
                {
                    mask |= Self::BIT_LIVE_SOURCES;
                }
            }
        }
        if let Some(h) = handlers {
            if h.has_press_scale() || h.press_offset.is_some() {
                mask |= Self::BIT_HOVER_OR_PRESS_NODES;
            }
            if let Some(m) = h.mid.get() {
                if m.on_layout.is_some() {
                    mask |= Self::BIT_ON_LAYOUT;
                }
                if m.on_visible.is_some() {
                    mask |= Self::BIT_ON_VISIBLE;
                }
                if let Some(hr) = m.rare.get() {
                    if hr.on_screen_layout.is_some() {
                        mask |= Self::BIT_ON_SCREEN_LAYOUT;
                    }
                    if hr.on_drawn_layout.is_some() {
                        mask |= Self::BIT_ON_DRAWN_LAYOUT;
                    }
                    if hr.drawn_rect.is_some() {
                        mask |= Self::BIT_DRAWN_RECT;
                    }
                    if hr.reveal_caret.is_some() {
                        mask |= Self::BIT_REVEAL_CARET;
                    }
                    if hr.on_intersection.is_some() {
                        mask |= Self::BIT_ON_VISIBLE;
                    }
                    if hr.on_visible_rows.is_some()
                        || hr.on_fully_visible_rows.is_some()
                        || hr.on_visible_rows_detail.is_some()
                    {
                        mask |= Self::BIT_ON_VISIBLE_ROWS;
                    }
                    if hr.on_scroll_offset.is_some() {
                        mask |= Self::BIT_ON_SCROLL_OFFSET;
                    }
                    if hr.on_scroll_offset_tx.is_some() {
                        mask |= Self::BIT_ON_SCROLL_OFFSET_TX;
                    }
                    if hr.on_at_bottom.is_some()
                        || hr.on_far_from_bottom.is_some()
                        || hr.on_near_top.is_some()
                    {
                        mask |= Self::BIT_AT_BOTTOM;
                    }
                    if (mask & Self::BIT_SCROLLS) != 0 && hr.on_scroll_snap.is_some() {
                        mask |= Self::BIT_SCROLL_SNAPS;
                    }
                }
            }
        }
        if let Some(vx) = vis_extra {
            if vx.box_paint.hover.a > 0.0 || vx.box_paint.press.a > 0.0 {
                mask |= Self::BIT_HOVER_OR_PRESS_NODES;
            }
            if let Some(v) = vx.cold.get() {
                if v.hover_alone || v.hover_fill.is_some() || v.press_fill.is_some() {
                    mask |= Self::BIT_HOVER_OR_PRESS_NODES;
                }
                if let Some(ve) = v.rare.get().and_then(|r| r.extra.get()) {
                    if let Some(shader) = ve.shader.as_ref() {
                        if shader.has_live() {
                            mask |= Self::BIT_LIVE | Self::BIT_LIVE_SOURCES;
                        } else if shader.has_textures() {
                            mask |= Self::BIT_LIVE_SOURCES;
                        }
                    }
                    if ve.shape_builder.as_ref().is_some_and(|sb| sb.live_source().is_some()) {
                        mask |= Self::BIT_LIVE | Self::BIT_LIVE_SOURCES;
                    }
                    if ve.pixels.is_some() {
                        mask |= Self::BIT_LIVE_SOURCES;
                    }
                    if ve.group_motion.is_some()
                        || ve.hover_share.is_some()
                        || ve.group_scale.is_some()
                    {
                        mask |= Self::BIT_HOVER_GROUP_MEMBERS | Self::BIT_HOVER_OR_PRESS_NODES;
                    } else if (mask & Self::BIT_HOVER_OR_PRESS_NODES) == 0
                        && (ve.hover_scale.is_some()
                            || ve.hover_border.is_some()
                            || ve.hover_radius.is_some()
                            || ve.hover_brightness.is_some()
                            || ve.press_color.is_some()
                            || ve.press_border.is_some()
                            || ve.press_brightness.is_some())
                    {
                        mask |= Self::BIT_HOVER_OR_PRESS_NODES;
                    }
                }
            }
        }
        mask
    }

    /// Appends `i` to every list whose bit is set in `mask` (ordered by [`Self::lists`]), without
    /// materializing a temporary `[&mut Vec<usize>; 16]` array on the caller's stack.
    #[inline(never)]
    fn push_mask(&mut self, i: usize, mut mask: u16) {
        while mask != 0 {
            let bit = mask.trailing_zeros();
            mask &= mask - 1;
            let list = match bit {
                0 => &mut self.scrolls,
                1 => &mut self.on_layout,
                2 => &mut self.on_screen_layout,
                3 => &mut self.on_drawn_layout,
                4 => &mut self.on_visible,
                5 => &mut self.on_visible_rows,
                6 => &mut self.on_scroll_offset,
                7 => &mut self.at_bottom,
                8 => &mut self.live,
                9 => &mut self.scroll_snaps,
                10 => &mut self.drawn_rect,
                11 => &mut self.reveal_caret,
                12 => &mut self.hover_group_members,
                13 => &mut self.live_sources,
                14 => &mut self.on_scroll_offset_tx,
                _ => {
                    debug_assert_eq!(bit, 15);
                    &mut self.hover_or_press_nodes
                }
            };
            list.push(i);
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        for list in self.lists_mut() {
            list.clear();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_node(&mut self, i: usize, n: &Node) {
        self.clear_rewind_targets();
        let mask = Self::classify_mask(n);
        if mask != 0 {
            self.push_mask(i, mask);
        }
    }

    /// Carries every sparse list's indices within `old_start..old_end` from `prev` into `self`,
    /// shifted to `new_start..new_start + (old_end - old_start)`.
    #[inline]
    #[doc(hidden)] pub fn carry_range(
        &mut self,
        prev: &Self,
        old_start: usize,
        old_end: usize,
        new_start: usize,
    ) {
        for (src, dst) in prev.lists().into_iter().zip(self.lists_mut()) {
            if src.is_empty() {
                continue;
            }
            let lo = src.partition_point(|&i| i < old_start);
            for &oi in &src[lo..] {
                if oi >= old_end {
                    break;
                }
                dst.push(new_start + (oi - old_start));
            }
        }
    }

    #[doc(hidden)] pub fn copy_from(&mut self, src: &Self) {
        for (s, d) in src.lists().into_iter().zip(self.lists_mut()) {
            d.clear();
            d.extend_from_slice(s);
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        for list in self.lists_mut() {
            crate::runtime::rest::shrink_vec(list, 16);
        }
    }

    #[doc(hidden)] pub fn rest_clear(&mut self) {
        for list in self.lists_mut() {
            crate::runtime::rest::shrink_clear(list, 16);
        }
    }

    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.lists()
            .into_iter()
            .map(|v| v.capacity() * size_of::<usize>())
            .sum::<usize>()
            + self
                .rewind_targets
                .get()
                .map_or(0, |v| v.capacity() * size_of::<usize>())
    }

    fn fill(&mut self, nodes: &[Node]) {
        self.clear();
        for (i, n) in nodes.iter().enumerate() {
            let mask = Self::classify_mask(n);
            if mask != 0 {
                self.push_mask(i, mask);
            }
        }
    }

    /// Whether these are the lists of `nodes`, found without allocating (a test counting a
    /// frame's allocations runs this check too).
    #[cfg(any(test, feature = "test-helpers"))]
    fn describe(&self, nodes: &[Node]) -> bool {
        let lists = self.lists();
        let mut next = [0usize; 16];
        let mut same = true;
        for (i, n) in nodes.iter().enumerate() {
            let mut mask = Self::classify_mask(n);
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                same &= lists[k].get(next[k]) == Some(&i);
                next[k] += 1;
            }
        }
        same && lists.iter().zip(next).all(|(list, n)| list.len() == n)
    }
}

/// The nodes a list was made from: commit, nodes generation, count and buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
struct MadeFrom {
    #[doc(hidden)] pub commit: u64,
    nodes_gen: u64,
    #[doc(hidden)] pub len: usize,
    at: *const Node,
}

struct FreshEntry {
    at: *const Node,
    #[doc(hidden)] pub len: usize,
    nodes_gen: u64,
    #[doc(hidden)] pub lists: std::rc::Weak<NodeLists>,
}

rune_core::tls::thread_local! {
    static FRESH_NODE_LISTS: std::cell::RefCell<Vec<FreshEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn unregister_fresh(old: Option<MadeFrom>) {
    let Some(old) = old else { return };
    let Ok(()) = FRESH_NODE_LISTS.try_with(|cell| {
        let mut entries = cell.borrow_mut();
        entries.retain(|e| {
            !(e.at == old.at && e.len == old.len && e.nodes_gen == old.nodes_gen)
                && e.lists.strong_count() > 0
        });
        if entries.is_empty() && entries.capacity() > 32 {
            entries.shrink_to(16);
        }
    }) else {
        return;
    };
}

fn register_fresh(made: MadeFrom, lists: &Rc<NodeLists>) {
    if made.len == 0 {
        return;
    }
    let Ok(()) = FRESH_NODE_LISTS.try_with(|cell| {
        let mut entries = cell.borrow_mut();
        entries.retain(|e| !(e.at == made.at && e.len == made.len) && e.lists.strong_count() > 0);
        entries.push(FreshEntry {
            at: made.at,
            len: made.len,
            nodes_gen: made.nodes_gen,
            lists: Rc::downgrade(lists),
        });
    }) else {
        return;
    };
}

/// Looks up the active thread's fresh `NodeLists` and `nodes_gen` for `nodes` in O(1) when
/// `TreeState::node_lists` or `TreeState::install_node_lists` already populated them for this
/// exact buffer and length.
#[inline]
#[doc(hidden)] pub fn lookup_fresh_node_lists(nodes: &[Node]) -> Option<(Rc<NodeLists>, u64)> {
    if nodes.is_empty() {
        return None;
    }
    let at = nodes.as_ptr();
    let len = nodes.len();
    FRESH_NODE_LISTS
        .try_with(|cell| {
            let entries = cell.borrow();
            for e in entries.iter().rev() {
                if e.at == at
                    && e.len == len
                    && let Some(rc) = e.lists.upgrade()
                {
                    return Some((rc, e.nodes_gen));
                }
            }
            None
        })
        .ok()
        .flatten()
}

/// The lists of the current nodes, while they hold.
#[derive(Default)]
#[doc(hidden)] pub struct KeptLists {
    /// None until a commit installs them or a frame asks for them, and after `rest`: a runtime
    /// keeping none allocates nothing. Some whenever `made` is.
    #[doc(hidden)] pub lists: Option<Rc<NodeLists>>,
    made: Option<MadeFrom>,
}

impl Drop for KeptLists {
    fn drop(&mut self) {
        unregister_fresh(self.made.take());
    }
}

impl KeptLists {
    /// The nodes changed under the same commit.
    #[doc(hidden)] pub fn forget(&mut self) {
        unregister_fresh(self.made.take());
    }

    /// Lets the lists go. Allocates nothing, however often it runs.
    #[doc(hidden)] pub fn rest(&mut self) {
        unregister_fresh(self.made.take());
        self.lists = None;
    }
}

impl types::TreeState {
    /// Returns the cached `NodeLists` in O(1) when they already match `self.nodes` as of `commit`.
    #[inline]
    #[doc(hidden)] pub fn fresh_node_lists(&self, commit: u64) -> Option<&NodeLists> {
        let made = MadeFrom {
            commit,
            nodes_gen: self.nodes_gen(),
            len: self.nodes.len(),
            at: self.nodes.as_ptr(),
        };
        (self.lists.made == Some(made))
            .then_some(self.lists.lists.as_deref())
            .flatten()
    }

    /// The lists of `self.nodes` as of `commit`, made again when the nodes changed.
    #[doc(hidden)] pub fn node_lists(&mut self, commit: u64) -> Rc<NodeLists> {
        let made = MadeFrom {
            commit,
            nodes_gen: self.nodes_gen(),
            len: self.nodes.len(),
            at: self.nodes.as_ptr(),
        };
        let kept = &mut self.lists;
        let fresh = kept.made == Some(made);
        if !fresh {
            // Drop any Weak handle before `Rc::get_mut` so unique lists reuse capacity in place.
            unregister_fresh(kept.made.take());
            let lists = kept.lists.get_or_insert_with(Rc::default);
            match Rc::get_mut(lists) {
                Some(lists) => lists.fill(&self.nodes),
                None => *lists = Rc::new(NodeLists::of(&self.nodes)),
            }
            kept.made = Some(made);
            register_fresh(made, lists);
        }
        let lists = kept.lists.get_or_insert_with(Rc::default);
        #[cfg(any(test, feature = "test-helpers"))]
        assert!(
            lists.describe(&self.nodes),
            "the kept node lists are out of step with the nodes"
        );
        Rc::clone(lists)
    }

    /// Installs `NodeLists` for `self.nodes` as of `commit` from a pre-scanned `present` summary
    /// covering `0..present_len`, scanning only any exiting tail nodes in `present_len..nodes.len()`
    /// and stamping the cache so `node_lists(commit)` hits in O(1).
    #[doc(hidden)] pub fn install_node_lists(
        &mut self,
        commit: u64,
        present: &NodeLists,
        present_len: usize,
    ) {
        let made = MadeFrom {
            commit,
            nodes_gen: self.nodes_gen(),
            len: self.nodes.len(),
            at: self.nodes.as_ptr(),
        };
        // Drop any Weak handle before `Rc::get_mut` so unique lists reuse capacity in place.
        unregister_fresh(self.lists.made.take());
        let lists = self.lists.lists.get_or_insert_with(Rc::default);
        let tail = &self.nodes[present_len..];
        let populate = |out: &mut NodeLists| {
            out.copy_from(present);
            for (offset, n) in tail.iter().enumerate() {
                out.push_node(present_len + offset, n);
            }
        };
        match Rc::get_mut(lists) {
            Some(out) => populate(out),
            None => {
                let mut out = NodeLists::default();
                populate(&mut out);
                *lists = Rc::new(out);
            }
        }
        self.lists.made = Some(made);
        register_fresh(made, lists);
        #[cfg(any(test, feature = "test-helpers"))]
        assert!(
            lists.describe(&self.nodes),
            "the incrementally installed node lists are out of step with the nodes"
        );
    }

    /// The first node at `path` that `keep` takes, as a scan from the first node finds it, but
    /// through `path_ids` and `node_index` when they name a node at `path`. A path `path_ids`
    /// doesn't hold has no node: every node's id comes from it, and it forgets a path only once
    /// no node has its id. An index that misses (mid-commit, when it already describes the next
    /// tree) falls back to the scan.
    #[inline]
    #[doc(hidden)] pub fn find_path(
        &self,
        path: &str,
        keep: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        self.find_path_dyn(path, &keep)
    }

    #[inline(never)]
    fn find_path_dyn(&self, path: &str, keep: &dyn Fn(usize) -> bool) -> Option<usize> {
        let scan = || {
            self.nodes
                .iter()
                .enumerate()
                .position(|(i, n)| n.path == path && keep(i))
        };
        let found = self.path_ids.get(path).and_then(|id| {
            self.node_index
                .get(id)
                .copied()
                .filter(|&i| self.nodes.get(i).is_some_and(|n| n.path == path) && keep(i))
                .or_else(scan)
        });
        #[cfg(any(test, feature = "test-helpers"))]
        assert_eq!(
            found,
            scan(),
            "finding {path:?} through its id differs from a scan"
        );
        found
    }
}

impl RuntimeCore {
    /// The lists of the current nodes (see the module docs).
    #[inline]
    #[doc(hidden)] pub fn node_lists(&mut self) -> Rc<NodeLists> {
        self.tree.node_lists(self.commit.commit_gen())
    }
}
