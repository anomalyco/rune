//! Incremental accessibility walk cache: skips rehashing text and re-evaluating roles/fingerprints
//! for unchanged subtrees across non-scroll commits, `LiveText` ticks, focus moves, and
//! announcements while reusing scratch `Vec` buffers and maintaining bit-exact parity with a fresh
//! full-tree [`super::walk::walk`].

use accesskit::{NodeId as AkId, Role};
use rune_motion::NodeId;
use rustc_hash::FxHashMap;

use super::super::key_index::{NodeIx, Relations};
use super::super::node::A11yModalMask;
use super::walk::{self, WalkCtx, WalkOut, merge_set_size, own_content_print};
use super::{ROOT, Walk, WalkView, element_id, link_id, mix};
use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, Node};

mod buf;
mod hash;

use buf::{CachedNode, Span, WalkBuf, propagate_proxy_focus, propagate_set_size, remap_slot};
pub(super) use hash::A11yGauge;
use hash::{
    InhState, clear_cap, input_focus_hash, live_geom_hash, node_geom_hash, node_has_relation,
    shrink_vec, step_child_inh, vec_bytes,
};

const NONE: u32 = u32::MAX;
const F_EMITTED: u16 = 1 << 0;
const F_DYNAMIC: u16 = 1 << 1;
const F_HAS_RELATION: u16 = 1 << 2;
const F_CARET_BROWSE: u16 = 1 << 3;
const F_VIRTUAL_LIST: u16 = 1 << 4;
const F_VIRTUAL_ROW: u16 = 1 << 5;
const F_HAD_TAIL_CHILD: u16 = 1 << 6;

/// Deterministic walk counters for unit tests verifying clean-subtree skipping.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct A11yWalkStats {
    /// Nodes whose `spoken_text` / `label` own-content hash was recomputed.
    pub(crate) content_hashed: usize,
    /// Nodes evaluated via `a11y_visit_node` (not skipped inside a clean subtree).
    pub(crate) nodes_visited: usize,
    /// Nodes skipped inside reused clean subtrees.
    pub(crate) nodes_skipped: usize,
    /// Maximal clean subtrees reused without walking their descendants.
    pub(crate) subtrees_skipped: usize,
    /// Whether the update took the focus-only fast path skipping the full `a11y_walk`.
    pub(crate) focus_only: bool,
}

pub(super) struct A11yWalkOutcome {
    pub(super) relations_dirty: bool,
    #[cfg(test)]
    pub(super) stats: A11yWalkStats,
}

/// Double-buffered walk cache and reusable scratch storage owned by [`super::A11yTree`].
#[derive(Default)]
pub(super) struct WalkCache {
    prev: WalkBuf,
    next: WalkBuf,
    long_fields: Vec<(usize, Walk, u64)>,
    focus: u64,
    proxy_focus: Option<AkId>,
    scale_bits: u32,
    web_focus: bool,
    prev_commits: u64,
    prev_live_text_gen: u64,
    prev_nodes_gen: u64,
    prev_caret_sel_hash: u64,
    prev_modal_active: bool,
    prev_has_exiting: bool,
    prev_focused: Option<NodeIx>,
    input_watch: Vec<(usize, u64)>,
    help_cut_watch: Vec<(u32, Option<NodeIx>)>,
    live_geom_watch: Vec<(usize, u32, u32, u64)>,
    old: Vec<u32>,
    end: Vec<u32>,
    own_clean: Vec<bool>,
    content_clean: Vec<bool>,
    walk_clean: Vec<bool>,
    tail_anc: Vec<bool>,
    geom_hashes: Vec<u64>,
    node_flags: Vec<u16>,
    open: Vec<usize>,
    by_id: HashMap<NodeId, u32>,
    content: Vec<u64>,
    own_content: Vec<u64>,
    content_stack: Vec<(usize, bool)>,
    kids_tmp: Vec<usize>,
    child_inh: Vec<InhState>,
    kid_prints: Vec<u64>,
    slot_is_new: Vec<bool>,
    spoken: FxHashMap<usize, Option<String>>,
}

impl WalkCache {
    pub(super) fn allows_focus_only(&self, view: SemanticView<'_>) -> bool {
        let nodes = view.nodes();
        let is_input = |i: usize| nodes.get(i).is_some_and(|n| n.input.is_some());
        if self.prev_focused.is_some_and(|i| is_input(i.get()))
            || view.focused_index().is_some_and(is_input)
        {
            return false;
        }
        self.input_watch.iter().all(|&(i, prev)| {
            nodes
                .get(i)
                .is_some_and(|n| input_focus_hash(view, n) == prev)
        }) && self.help_cut_watch.iter().all(|&(i, prev_len)| {
            view.node_help_text(i as usize)
                .and_then(|s| NodeIx::from_usize(s.len()))
                == prev_len
        }) && self
            .live_geom_watch
            .iter()
            .all(|&(i, s0, s1, prev)| live_geom_hash(view, i, s0, s1) == prev)
    }

    #[inline]
    pub(super) fn note_focus_only(&mut self, focused: Option<usize>) {
        self.prev_focused = focused.and_then(NodeIx::from_usize);
    }
    #[inline]
    pub(super) fn matches_nodes_gen(&self, nodes_gen: u64) -> bool {
        !self.prev.nodes.is_empty() && self.prev_nodes_gen == nodes_gen
    }

    pub(super) fn as_view(&self) -> WalkView<'_> {
        WalkView {
            slots: &self.prev.slots,
            kids: &self.prev.kids,
            focus: AkId(self.focus),
            proxy_focus: self.proxy_focus,
            scrollers: &self.prev.scrollers,
            sticky_nodes: &self.prev.sticky,
            long_fields: &self.long_fields,
            modal_hidden_live: &self.prev.modal_live,
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.prev.heap_bytes()
            + self.next.heap_bytes()
            + vec_bytes(&self.long_fields)
            + vec_bytes(&self.input_watch)
            + vec_bytes(&self.help_cut_watch)
            + vec_bytes(&self.live_geom_watch)
            + vec_bytes(&self.old)
            + vec_bytes(&self.end)
            + vec_bytes(&self.own_clean)
            + vec_bytes(&self.content_clean)
            + vec_bytes(&self.walk_clean)
            + vec_bytes(&self.tail_anc)
            + vec_bytes(&self.geom_hashes)
            + vec_bytes(&self.node_flags)
            + vec_bytes(&self.open)
            + self.by_id.capacity() * std::mem::size_of::<(NodeId, u32)>()
            + vec_bytes(&self.content)
            + vec_bytes(&self.own_content)
            + vec_bytes(&self.content_stack)
            + vec_bytes(&self.kids_tmp)
            + vec_bytes(&self.child_inh)
            + vec_bytes(&self.kid_prints)
            + vec_bytes(&self.slot_is_new)
            + self.spoken.capacity() * std::mem::size_of::<(usize, Option<String>)>()
            + self
                .spoken
                .values()
                .flatten()
                .map(String::capacity)
                .sum::<usize>()
    }

    pub(super) fn rest(&mut self) {
        let n_cap = self.prev.nodes.len().saturating_mul(2).max(64);
        let s_cap = self.prev.slots.len().saturating_mul(2).max(64);
        self.prev.shrink(false, n_cap, s_cap);
        self.next.shrink(true, n_cap, s_cap);
        shrink_vec(&mut self.long_fields, 16);
        shrink_vec(&mut self.input_watch, 16);
        shrink_vec(&mut self.help_cut_watch, 16);
        shrink_vec(&mut self.live_geom_watch, 16);
        for v in [&mut self.old, &mut self.end] {
            clear_cap(v, n_cap);
        }
        for v in [
            &mut self.own_clean,
            &mut self.content_clean,
            &mut self.walk_clean,
            &mut self.tail_anc,
        ] {
            clear_cap(v, n_cap);
        }
        for v in [
            &mut self.geom_hashes,
            &mut self.content,
            &mut self.own_content,
        ] {
            clear_cap(v, n_cap);
        }
        clear_cap(&mut self.node_flags, n_cap);
        clear_cap(&mut self.child_inh, n_cap);
        clear_cap(&mut self.open, 32);
        clear_cap(&mut self.content_stack, 32);
        clear_cap(&mut self.kids_tmp, 32);
        clear_cap(&mut self.kid_prints, s_cap);
        clear_cap(&mut self.slot_is_new, s_cap);
        self.by_id.clear();
        if self.by_id.capacity() > n_cap {
            self.by_id.shrink_to(n_cap);
        }
        self.spoken.clear();
        if self.spoken.capacity() > 32 {
            self.spoken.shrink_to(32);
        }
    }

    fn reset_scan_scratch(&mut self, n: usize) {
        self.old.clear();
        self.old.resize(n, NONE);
        self.end.clear();
        self.end.resize(n, n as u32);
        for v in [
            &mut self.own_clean,
            &mut self.content_clean,
            &mut self.walk_clean,
            &mut self.tail_anc,
        ] {
            v.clear();
            v.resize(n, false);
        }
        self.geom_hashes.clear();
        self.geom_hashes.reserve(n);
        self.node_flags.clear();
        self.node_flags.reserve(n);
        self.open.clear();
        self.by_id.clear();
        self.input_watch.clear();
        self.help_cut_watch.clear();
        self.live_geom_watch.clear();
    }

    /// Reuses a clean cached subtree rooted at `o` into `self.next` starting at `i`, remapping
    /// element and slot indices in place without visiting descendants.
    fn copy_subtree(
        &mut self,
        i: usize,
        o: usize,
        len: usize,
        cur_slot: usize,
        root_up: u32,
    ) -> CachedNode {
        let r = self.prev.nodes[o];
        let (outer, old_ss, new_ss) = (
            r.outer_slot as usize,
            r.slots.0 as usize,
            self.next.slots.len(),
        );
        let (new_ks, new_scs, new_sts, new_ms) = (
            self.next.kids.len() as u32,
            self.next.scrollers.len() as u32,
            self.next.sticky.len() as u32,
            self.next.modal_live.len() as u32,
        );
        for s in &self.prev.slots[r.slots.range()] {
            let mut copied = *s;
            copied.element = copied.element.map(|oe| i + (oe - o));
            copied.walk.slot = remap_slot(copied.walk.slot, outer, old_ss, new_ss, cur_slot);
            self.next.slots.push(copied);
            self.kid_prints.push(0);
            self.slot_is_new.push(false);
        }
        for &(old_parent, kid_id) in &self.prev.kids[r.kids.range()] {
            let new_parent = if old_parent == outer {
                self.kid_prints[cur_slot] = mix(self.kid_prints[cur_slot], kid_id.0);
                cur_slot
            } else {
                new_ss + (old_parent - old_ss)
            };
            self.next.kids.push((new_parent, kid_id));
        }
        for &(old_elem, old_w) in &self.prev.scrollers[r.scrollers.range()] {
            let mut copied_w = old_w;
            copied_w.slot = remap_slot(copied_w.slot, outer, old_ss, new_ss, cur_slot);
            self.next.scrollers.push((i + (old_elem - o), copied_w));
        }
        for &(old_elem, origin) in &self.prev.sticky[r.sticky.range()] {
            self.next.sticky.push((i + (old_elem - o), origin));
        }
        self.next
            .modal_live
            .extend_from_slice(&self.prev.modal_live[r.modal_live.range()]);
        let new_ss_u32 = new_ss as u32;
        for rel in 0..len {
            let mut rec = self.prev.nodes[o + rel];
            if rel == 0 {
                rec.up = root_up;
            }
            rec.end = (i + (rec.end as usize - o)) as u32;
            rec.slots = rec.slots.rebase(r.slots.0, new_ss_u32);
            rec.kids = rec.kids.rebase(r.kids.0, new_ks);
            rec.scrollers = rec.scrollers.rebase(r.scrollers.0, new_scs);
            rec.sticky = rec.sticky.rebase(r.sticky.0, new_sts);
            rec.modal_live = rec.modal_live.rebase(r.modal_live.0, new_ms);
            rec.outer_slot =
                remap_slot(rec.outer_slot as usize, outer, old_ss, new_ss, cur_slot) as u32;
            self.next.nodes[i + rel] = rec;
        }
        r
    }

    fn compute_content_prints(
        &mut self,
        nodes: &[Node],
        has_non_contiguous: bool,
        #[cfg(test)] stats: &mut A11yWalkStats,
    ) {
        let n = nodes.len();
        self.content.resize(n, 0);
        self.own_content.resize(n, 0);
        let (own_clean, old, prev_nodes) = (&self.own_clean, &self.old, &self.prev.nodes);
        if has_non_contiguous {
            // Non-contiguous exiting tail nodes fold into earlier present parents: run the exact
            // reverse loop while still reusing cached `own_content` for every clean node.
            self.content.fill(0);
            for j in (0..n).rev() {
                let own = resolve_own_content(
                    nodes,
                    own_clean,
                    old,
                    prev_nodes,
                    j,
                    #[cfg(test)]
                    stats,
                );
                self.own_content[j] = own;
                self.content[j] = mix(self.content[j], own);
                if let Some(p) = nodes[j].parent() {
                    self.content[p] = mix(self.content[p], self.content[j]);
                }
            }
            return;
        }
        self.content_stack.clear();
        let mut root = 0usize;
        while root < n {
            if !self.content_clean[root] {
                self.content_stack.push((root, false));
                while let Some((u, ready)) = self.content_stack.pop() {
                    let u_end = self.end[u] as usize;
                    if !ready {
                        self.content_stack.push((u, true));
                        let mut c = u + 1;
                        while c < u_end {
                            if !self.content_clean[c] {
                                self.content_stack.push((c, false));
                            }
                            c = self.end[c] as usize;
                        }
                        continue;
                    }
                    self.kids_tmp.clear();
                    let mut c = u + 1;
                    while c < u_end {
                        self.kids_tmp.push(c);
                        c = self.end[c] as usize;
                    }
                    let mut acc = 0u64;
                    for &c in self.kids_tmp.iter().rev() {
                        let sub = if self.content_clean[c] {
                            prev_nodes[old[c] as usize].sub_content
                        } else {
                            self.content[c]
                        };
                        acc = mix(acc, sub);
                    }
                    let own = resolve_own_content(
                        nodes,
                        own_clean,
                        old,
                        prev_nodes,
                        u,
                        #[cfg(test)]
                        stats,
                    );
                    self.own_content[u] = own;
                    self.content[u] = mix(acc, own);
                }
            }
            root = self.end[root] as usize;
        }
    }
}

#[inline]
fn resolve_own_content(
    nodes: &[Node],
    own_clean: &[bool],
    old: &[u32],
    prev_nodes: &[CachedNode],
    idx: usize,
    #[cfg(test)] stats: &mut A11yWalkStats,
) -> u64 {
    if own_clean[idx] {
        prev_nodes[old[idx] as usize].own_content
    } else {
        #[cfg(test)]
        {
            stats.content_hashed += 1;
        }
        own_content_print(&nodes[idx])
    }
}

/// Incremental accessibility walk backed by `cache`. Skips rehashing `spoken_text` / `label`
/// for every node whose `epoch` is preserved, and reuses cached `Slot` / child / scroller /
/// sticky / modal-live ranges for clean subtrees under matching inherited context.
pub(super) fn walk_cached(
    view: SemanticView<'_>,
    modal_mask: Option<&A11yModalMask>,
    rels: &Relations<'_>,
    cache: &mut WalkCache,
    full: bool,
    caret_sel_hash: u64,
) -> A11yWalkOutcome {
    let nodes = view.nodes();
    let n_nodes = nodes.len();
    let (scale_bits, web_focus, modal_active) = (
        view.scale().to_bits(),
        view.web_focus(),
        modal_mask.is_some(),
    );
    let (has_sticky, has_virtuals, nodes_gen) =
        (view.has_sticky(), view.has_virtuals(), view.nodes_gen());

    let can_use_prev = !full
        && !cache.prev.nodes.is_empty()
        && cache.scale_bits == scale_bits
        && cache.web_focus == web_focus;
    let commits = view.commits();
    let live_text_gen = view.live_text_gen();
    let tree_changed = commits != cache.prev_commits || nodes_gen != cache.prev_nodes_gen;
    let relations_dirty = tree_changed
        || live_text_gen != cache.prev_live_text_gen
        || modal_active != cache.prev_modal_active
        || cache.prev_has_exiting;
    let caret_dirty = tree_changed
        || live_text_gen != cache.prev_live_text_gen
        || caret_sel_hash != cache.prev_caret_sel_hash;

    // Step 1: Match `old[i]`, compute contiguous subtree `end[i]`, scalar `geom_hash[i]`, and node flags.
    cache.reset_scan_scratch(n_nodes);
    let (mut cursor, mut has_any_exiting, mut has_non_contiguous) = (0usize, false, false);
    for (i, n) in nodes.iter().enumerate() {
        let parent = n.parent();
        while let Some(&r) = cache.open.last()
            && parent.is_none_or(|p| r > p)
        {
            cache.end[r] = i as u32;
            cache.open.pop();
        }
        let contiguous =
            parent.map_or_else(|| cache.open.is_empty(), |p| cache.open.last() == Some(&p));
        if !contiguous || has_non_contiguous {
            has_non_contiguous = true;
            cache.tail_anc[i] = true;
            let mut cur = parent;
            while let Some(a) = cur {
                if cache.tail_anc[a] {
                    break;
                }
                cache.tail_anc[a] = true;
                cur = nodes[a].parent();
            }
        }
        cache.open.push(i);
        let is_input = n.input.is_some();
        let has_help_cut_target = n.has_help_cut_target();
        if is_input {
            cache.input_watch.push((i, input_focus_hash(view, n)));
        }
        if has_help_cut_target {
            cache.help_cut_watch.push((
                i as u32,
                view.node_help_text(i)
                    .and_then(|s| NodeIx::from_usize(s.len())),
            ));
        }
        if n.has_live_geometry() {
            cache.live_geom_watch.push((i, NONE, NONE, 0));
        }
        let is_exiting = view.is_exiting(n.id);
        has_any_exiting |= is_exiting;

        let mut flags = 0u16;
        if is_input || n.has_live_range() || has_help_cut_target {
            flags |= F_DYNAMIC;
        }
        if node_has_relation(n) {
            flags |= F_HAS_RELATION;
        }
        if !is_input && view.is_caret_browsing_node(n) {
            flags |= F_CARET_BROWSE;
        }
        if has_virtuals {
            if view.contains_virtual(&n.path) {
                flags |= F_VIRTUAL_LIST;
            }
            if parent.is_some_and(|p| (cache.node_flags[p] & F_VIRTUAL_LIST) != 0) {
                flags |= F_VIRTUAL_ROW;
            }
        }
        let geom = node_geom_hash(view, i, n, modal_mask, has_sticky, is_exiting);
        cache.geom_hashes.push(geom);
        cache.node_flags.push(flags);

        if !can_use_prev {
            continue;
        }
        let o = if cache.prev.nodes.get(cursor).is_some_and(|r| r.id == n.id) {
            Some(cursor)
        } else {
            if cache.by_id.is_empty() {
                cache.by_id.extend(
                    cache
                        .prev
                        .nodes
                        .iter()
                        .enumerate()
                        .map(|(oi, r)| (r.id, oi as u32)),
                );
            }
            cache.by_id.get(&n.id).map(|&oi| oi as usize)
        };
        let Some(o) = o else { continue };
        cache.old[i] = o as u32;
        cursor = o + 1;
        let r = &cache.prev.nodes[o];
        let same_epoch = r.epoch == n.epoch();
        let had_tail = (r.flags & F_HAD_TAIL_CHILD) != 0;
        if same_epoch && !is_input {
            cache.own_clean[i] = true;
            if !had_tail && !cache.tail_anc[i] {
                cache.content_clean[i] = true;
            }
        }
        let combined = flags | r.flags;
        if same_epoch
            && r.geom_hash == geom
            && (combined & F_DYNAMIC) == 0
            && !(relations_dirty && (combined & F_HAS_RELATION) != 0)
            && !(caret_dirty && (combined & F_CARET_BROWSE) != 0)
            && !(tree_changed && (combined & (F_VIRTUAL_LIST | F_VIRTUAL_ROW)) != 0)
            && !had_tail
            && !cache.tail_anc[i]
        {
            cache.walk_clean[i] = true;
        }
    }
    cache.open.clear();

    // Step 2: Bottom-up subtree isomorphism & cleanliness propagation.
    if can_use_prev {
        for i in (0..n_nodes).rev() {
            let o = cache.old[i];
            if cache.tail_anc[i]
                || o == NONE
                || (cache.prev.nodes[o as usize].end - o) != (cache.end[i] - i as u32)
            {
                cache.content_clean[i] = false;
                cache.walk_clean[i] = false;
            }
            if let Some(p) = nodes[i].parent() {
                let up = (i - p) as u32;
                let op = cache.old[p];
                let same_pos = o != NONE
                    && op != NONE
                    && op.checked_add(up) == Some(o)
                    && cache.prev.nodes[o as usize].up == up;
                if !same_pos || !cache.content_clean[i] {
                    cache.content_clean[p] = false;
                }
                if !same_pos || !cache.walk_clean[i] {
                    cache.walk_clean[p] = false;
                }
            }
        }
    }

    // Step 3: Incremental `content_prints` (hashes only `!own_clean[i]`).
    #[cfg(test)]
    let mut stats = A11yWalkStats::default();
    cache.compute_content_prints(
        nodes,
        has_non_contiguous,
        #[cfg(test)]
        &mut stats,
    );

    // Step 4: Top-down walk, jumping over clean subtrees whose inherited context matches.
    let root_walk = Walk {
        clip_y: [0.0, view.viewport().1],
        ..Walk::default()
    };
    let mut root_inh = InhState::default();
    root_inh.walk = root_walk;
    root_inh.hash = root_inh.compute_hash(Role::Window, true, false);

    cache.next.clear_for_walk(n_nodes, root_walk);
    cache.long_fields.clear();
    cache.kid_prints.clear();
    cache.kid_prints.push(0);
    cache.slot_is_new.clear();
    cache.slot_is_new.push(true);
    cache.child_inh.resize(n_nodes, InhState::default());
    cache.spoken.clear();
    cache.open.clear();

    let focused = view.focused_index();
    let link_focus = view.link_focus();
    let (mut focus, mut proxy_focus, mut i) = (ROOT, None, 0usize);
    while i < n_nodes {
        while let Some(&r) = cache.open.last()
            && (cache.end[r] as usize) <= i
        {
            cache.next.close_node(r);
            cache.open.pop();
        }
        let n = &nodes[i];
        let entering = n.parent().map_or(root_inh, |p| cache.child_inh[p]);
        let o = cache.old[i];

        if cache.walk_clean[i]
            && !entering.parent_is_leaf_control()
            && o != NONE
            && cache.prev.nodes[o as usize].inh_hash == entering.hash
        {
            let (o, end, cur_slot) = (o as usize, cache.end[i] as usize, entering.walk.slot);
            let len = end - i;
            let root_up = n.parent().map_or(0, |p| (i - p) as u32);
            let r = cache.copy_subtree(i, o, len, cur_slot, root_up);
            if let Some((sz, level)) = r.top_set_size {
                let incoming = (sz.get(), level);
                merge_set_size(&mut cache.next.slots[cur_slot].set_size, incoming);
                propagate_set_size(&cache.open, &mut cache.next.nodes, cur_slot, incoming);
            }
            if let Some(pf) = r.first_proxy_focus {
                proxy_focus.get_or_insert(pf);
                propagate_proxy_focus(&cache.open, &mut cache.next.nodes, pf);
            }
            if let Some(f) = focused
                && (i..end).contains(&f)
                && (cache.prev.nodes[o + (f - i)].flags & F_EMITTED) != 0
            {
                let fn_node = &nodes[f];
                let id = element_id(fn_node.id);
                focus = link_focus
                    .filter(|&k| fn_node.text().is_some_and(|t| k < t.cold.links.len()))
                    .map_or(id, |k| link_id(fn_node.id, k));
            }
            #[cfg(test)]
            {
                stats.subtrees_skipped += 1;
                stats.nodes_skipped += len;
            }
            i = end;
            continue;
        }

        let (own_c, sub_c) = if !has_non_contiguous && cache.content_clean[i] {
            let prev_r = &cache.prev.nodes[o as usize];
            (prev_r.own_content, prev_r.sub_content)
        } else {
            (cache.own_content[i], cache.content[i])
        };
        let (slots_s, kids_s, scrollers_s, sticky_s, modal_s) = (
            Span::start(cache.next.slots.len()),
            Span::start(cache.next.kids.len()),
            Span::start(cache.next.scrollers.len()),
            Span::start(cache.next.sticky.len()),
            Span::start(cache.next.modal_live.len()),
        );
        let outer_slot = entering.walk.slot;
        let mut w = entering.walk;
        let res = {
            let mut out = WalkOut {
                slots: &mut cache.next.slots,
                kids: &mut cache.next.kids,
                scrollers: &mut cache.next.scrollers,
                sticky_nodes: &mut cache.next.sticky,
                long_fields: &mut cache.long_fields,
                modal_hidden_live: &mut cache.next.modal_live,
                spoken: &mut cache.spoken,
                focus: &mut focus,
                proxy_focus: &mut proxy_focus,
            };
            let ctx = WalkCtx {
                modal_mask,
                rels,
                focused,
                has_sticky,
            };
            walk::visit_node(view, i, &mut w, sub_c, &ctx, &mut out)
        };
        let mut rec_flags = cache.node_flags[i];
        if res.emitted {
            rec_flags |= F_EMITTED;
            cache.kid_prints[outer_slot] = mix(cache.kid_prints[outer_slot], element_id(n.id).0);
            cache.kid_prints.push(0);
            cache.slot_is_new.push(true);
        }
        if cache.tail_anc[i] {
            rec_flags |= F_HAD_TAIL_CHILD;
        }
        cache.next.nodes[i] = CachedNode {
            id: n.id,
            epoch: n.epoch(),
            up: n.parent().map_or(0, |p| (i - p) as u32),
            end: cache.end[i],
            own_content: own_c,
            sub_content: sub_c,
            geom_hash: cache.geom_hashes[i],
            inh_hash: entering.hash,
            flags: rec_flags,
            slots: slots_s,
            kids: kids_s,
            scrollers: scrollers_s,
            sticky: sticky_s,
            modal_live: modal_s,
            outer_slot: outer_slot as u32,
            top_set_size: None,
            first_proxy_focus: None,
        };
        cache.open.push(i);
        if let Some((target, size, level)) = res.set_size_for_parent {
            propagate_set_size(&cache.open, &mut cache.next.nodes, target, (size, level));
        }
        if let Some(pf) = res.proxy_focus {
            propagate_proxy_focus(&cache.open, &mut cache.next.nodes, pf);
        }
        if (cache.end[i] as usize) > i + 1 || cache.tail_anc[i] {
            cache.child_inh[i] = step_child_inh(view, i, &entering, w, &cache.next.slots);
        }
        #[cfg(test)]
        {
            stats.nodes_visited += 1;
        }
        i += 1;
    }
    while let Some(r) = cache.open.pop() {
        cache.next.close_node(r);
    }

    // Step 5: Finalize root and newly visited slots (copied slots keep their final pre-mute print).
    cache.next.slots[0].print = walk::root_print(view);
    for (k, s) in cache.next.slots.iter_mut().enumerate() {
        if cache.slot_is_new[k] {
            s.print = mix(
                mix(s.print, cache.kid_prints[k]),
                s.set_size.map_or(0, |(sz, _)| sz as u64 + 1),
            );
        }
    }

    std::mem::swap(&mut cache.prev, &mut cache.next);
    cache.focus = proxy_focus.unwrap_or(focus).0;
    cache.proxy_focus = proxy_focus;
    cache.scale_bits = scale_bits;
    cache.web_focus = web_focus;
    cache.prev_commits = commits;
    cache.prev_live_text_gen = live_text_gen;
    cache.prev_nodes_gen = nodes_gen;
    cache.prev_caret_sel_hash = caret_sel_hash;
    cache.prev_modal_active = modal_active;
    cache.prev_has_exiting = has_any_exiting;
    cache.prev_focused = focused.and_then(NodeIx::from_usize);
    for &mut (i, ref mut s0, ref mut s1, ref mut hash) in &mut cache.live_geom_watch {
        let slots = &cache.prev.slots[cache.prev.nodes[i].slots.range()];
        let first = slots.iter().filter_map(|s| s.element).find(|&e| e != i);
        let last = first.and_then(|f| {
            slots
                .iter()
                .rev()
                .filter_map(|s| s.element)
                .find(|&e| e != i && e != f)
        });
        *s0 = first.map_or(NONE, |e| e as u32);
        *s1 = last.map_or(NONE, |e| e as u32);
        *hash = live_geom_hash(view, i, *s0, *s1);
    }

    A11yWalkOutcome {
        relations_dirty: full || relations_dirty,
        #[cfg(test)]
        stats,
    }
}
