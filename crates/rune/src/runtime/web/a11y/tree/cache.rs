//! Incremental 3-pass walk cache for the web DOM accessibility mirror.
//!
//! Stores double-buffered per-node stamps and `Rc<A11yItem>` outputs inside
//! [`super::super::A11yMirror`], keeping [`RuntimeCore::web_a11y_patch`] `&self` and adding zero
//! bytes to native `RuntimeCore`. Unchanged subtrees and unchanged descendant-independent
//! containers are reused via `Rc::clone` and emitted as [`ReusedItemSpan`] ranges.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::a11y::Role;
use rune_core::fx::FxHasher;

use super::pose::MirrorPose;
use super::{OWN_APP_SCROLL, OWN_NONE, OWN_PRES_TEST_ID, OWN_SCROLL_X, WalkState, app_scroll_value};
use crate::a11y::node::A11yModalMask;
use crate::el::ScrollAxes;
use crate::runtime::{Node, RuntimeCore};

mod buf;

pub(in super::super) use buf::{CachedBuf, CachedItem, MirrorTreeCache, ReusedItemSpan};
#[cfg(test)]
use buf::MirrorWalkStats;
use buf::{
    CacheSink, CachedWebNode, F_CARET_BROWSABLE, F_CARET_MAYBE, F_CLEARS_FLOW, F_DYNAMIC,
    F_FLOW_WORD, F_HAS_RELATION, F_INLINE_CANDIDATE, F_MERGED_INTO_PREV, F_NON_CONTIG,
    F_NO_REUSE_MASK, F_PASS1_MASK, F_POSITIONED_TEXT, F_SCROLLER, F_SUBTREE_GONE, F_VIRTUAL,
    F_VIRTUAL_LIST, GlobalStamp, NO_SCROLL, NONE, OpenRec, WebInh, close_web_node, copy_subtree,
    covers_all_unchanged, opt_to_u32, parents_match, push_reused_span, restore_inline, same_shift,
    sum_shifts, u32_to_opt,
};

const INH_IN_CONTROL: u16 = 1 << 0;
const INH_A11Y_DISABLED: u16 = 1 << 1;
const INH_FOCUS_DISABLED: u16 = 1 << 2;
const INH_PRESS_DISABLED: u16 = 1 << 3;
const INH_READ_ONLY: u16 = 1 << 4;
const INH_SECURE: u16 = 1 << 5;
const INH_DELEGATED_A11Y: u16 = 1 << 6;
const INH_CARET_GROUP: u16 = 1 << 7;
const INH_PARENT_INLINE_WIDGETS: u16 = 1 << 8;
const INH_PARENT_UNKEYED: u16 = 1 << 9;

impl RuntimeCore {
    #[inline]
    fn node_has_mirror_relation(&self, i: usize, n: &Node, has_portal: bool) -> bool {
        n.owns_portal()
            || n.a11y.more.as_deref().is_some_and(|m| m.labelled_by.is_some() || m.described_by.is_some() || m.controls.is_some() || m.owns.is_some())
            || (has_portal && n.key.is_some() && self.enclosing_portal_owner_index(i).is_some())
    }

    #[inline]
    fn scroll_step(&self, i: usize, n: &Node, is_page: bool, zoom: f32, entering: [f64; 2], pushed: bool) -> ([u32; 2], [f64; 2]) {
        if is_page && n.scroll_axes == ScrollAxes::X {
            let next = if pushed {
                let sh = self.node_scroll_shift(i, true);
                [entering[0] + sh[0], entering[1] + sh[1]]
            } else { entering };
            (NO_SCROLL, next)
        } else if !is_page && n.scroll.is_some() && n.input.is_none() {
            let has_st = self.scroll.scrolls.contains_key(&n.id) || self.has_retained_scroll_root(n.id);
            let sh = if has_st { self.node_scroll_shift(i, false) } else { [0.0, 0.0] };
            let bits = if has_st { app_scroll_value(sh, zoom).map(f32::to_bits) } else { NO_SCROLL };
            let next = if pushed { [entering[0] + sh[0], entering[1] + sh[1]] } else { entering };
            (bits, next)
        } else { (NO_SCROLL, entering) }
    }

    fn web_node_geom_hash(&self, i: usize, n: &Node, is_page: bool, selectable: bool, is_exiting: bool, in_scene: bool, elided: bool) -> u64 {
        let mut h = FxHasher::default();
        let tl_addr = n.text_layout().map_or(0usize, crate::text::TextLayout::address);
        let waiting = match n.text_layout() {
            Some(crate::text::TextLayout::Paragraphs(p)) => u8::from(p.waiting()),
            _ => 0,
        };
        let positioned = n.text_spec().and_then(crate::el::TextSpec::positioned);
        (tl_addr, waiting, positioned.map_or(0, |p| p.id()), n.text_epoch(), n.elided.map(|e| (e.head, e.tail, e.ellipsis_len))).hash(&mut h);
        ([n.local.w.to_bits(), n.local.h.to_bits()], n.target.map(f32::to_bits), self.tree.tables.node_inset(n).map(f32::to_bits)).hash(&mut h);
        if positioned.is_some() { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).to_bits().hash(&mut h); }
        let text_cut = n.help_cut && n.text_cut(&self.tree.tables, self.env.scale);
        let bits = u8::from(is_page && selectable) | (u8::from(is_exiting) << 1) | (u8::from(in_scene) << 2)
            | (u8::from(n.is_moved_stub()) << 3) | (u8::from(elided) << 4) | (u8::from(text_cut) << 5) | (u8::from(self.allowed(i)) << 6);
        bits.hash(&mut h);
        h.finish()
    }

    fn step_web_child_inh(&self, n: &Node, up: WebInh, own_role: Option<Role>, pushed_container: bool, root_lang: Option<crate::text::Language>) -> WebInh {
        let mut bits = up.bits & !(INH_IN_CONTROL | INH_PARENT_INLINE_WIDGETS | INH_PARENT_UNKEYED);
        if n.a11y.disabled { bits |= INH_A11Y_DISABLED; }
        if n.focus.disabled { bits |= INH_FOCUS_DISABLED; }
        if n.focus.disabled || (n.a11y.disabled && !n.a11y.disabled_pressable()) { bits |= INH_PRESS_DISABLED; }
        if n.a11y.more.as_ref().is_some_and(|m| m.read_only()) { bits |= INH_READ_ONLY; }
        if n.is_secure() { bits |= INH_SECURE; }
        if !n.a11y.disabled && n.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) { bits |= INH_DELEGATED_A11Y; }
        if n.selection_group() {
            if self.is_caret_browsing_node(n) { bits |= INH_CARET_GROUP; } else { bits &= !INH_CARET_GROUP; }
        }
        if n.text().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty()) { bits |= INH_PARENT_INLINE_WIDGETS; }
        if n.key.is_none() { bits |= INH_PARENT_UNKEYED; }
        let parent_lang = if pushed_container {
            (!n.is_secure() && !n.in_secure()).then(|| self.tree.tables.node_lang(n)).flatten().or(root_lang)
        } else {
            up.parent_lang
        };
        WebInh { bits, parent_flow: if pushed_container { n.flow() } else { up.parent_flow }, parent_lang, anc_semantic_role: own_role.or(up.anc_semantic_role) }
    }

    fn scan_same_topology(&self, cache: &mut MirrorTreeCache, zoom: f32, is_page: bool, root_pose: MirrorPose, text_changed: bool, layout_changed: bool) {
        let nodes = &self.tree.nodes;
        for (i, n) in nodes.iter().enumerate() {
            let prev_r = &cache.prev.nodes[i];
            let parent = n.parent();
            let entering = parent.map_or([0.0, 0.0], |p| cache.child_shift[p]);
            let up_pose = parent.map_or(root_pose, |p| cache.child_pose[p]);
            cache.expected_shift.push(entering);
            let mut flags = prev_r.flags & F_PASS1_MASK;
            let gone = (flags & F_SUBTREE_GONE) != 0;
            let (mut rect_bits, mut scroll_bits, mut c_shift, mut c_pose, mut geom) = ([0u32; 4], NO_SCROLL, entering, up_pose, 0u64);
            if !gone {
                let is_scroll_x = is_page && n.scroll_axes == ScrollAxes::X;
                let in_control = prev_r.items_start != NONE && (prev_r.inh.bits & INH_IN_CONTROL) != 0;
                let pushed = (flags & F_SCROLLER) != 0 && self.is_mirrored_scroller(i, is_page, in_control, None);
                let (rect, next_pose) = self.step_mirror_pose(i, up_pose, true, entering, pushed, zoom, is_scroll_x);
                rect_bits = rect.map(f32::to_bits);
                c_pose = next_pose;
                if (flags & F_SCROLLER) != 0 {
                    (scroll_bits, c_shift) = self.scroll_step(i, n, is_page, zoom, entering, pushed);
                }
                if (flags & F_CARET_MAYBE) != 0 && n.text().is_some() {
                    if self.caret_browsing_host_of(i).is_some() { flags |= F_CARET_BROWSABLE; } else { flags &= !F_CARET_BROWSABLE; }
                }
                geom = if layout_changed || (flags & F_POSITIONED_TEXT) != 0 {
                    let sel = cache.selects.get(i).copied().unwrap_or(false);
                    let elided = crate::runtime::commit::inline::is_elided_inline_child(nodes, i);
                    self.web_node_geom_hash(i, n, is_page, sel, false, self.scene.contains(n.id), elided)
                } else { prev_r.geom_hash };
            }
            cache.child_shift.push(c_shift);
            cache.child_pose.push(c_pose);
            cache.old[i] = i as u32;
            let clean = prev_r.id == n.id && prev_r.epoch == n.epoch() && (gone
                || (flags == (prev_r.flags & F_PASS1_MASK) && (flags & F_DYNAMIC) == 0
                    && !(text_changed && (flags & F_HAS_RELATION) != 0)
                    && rect_bits == prev_r.rect_bits && scroll_bits == prev_r.scroll_bits && geom == prev_r.geom_hash));
            cache.own_clean[i] = clean;
            cache.walk_clean[i] = clean;
            cache.cur.nodes.push(CachedWebNode::new_p1(n.id, n.epoch(), prev_r.up, prev_r.end, flags, rect_bits, scroll_bits, geom));
        }
    }

    fn scan_general(&self, cache: &mut MirrorTreeCache, zoom: f32, is_page: bool, root_pose: MirrorPose, modal_mask: Option<&A11yModalMask>, has_portal: bool, has_exiting: bool, can_use_prev: bool, tree_changed: bool, text_changed: bool) -> bool {
        let nodes = &self.tree.nodes;
        self.fill_subtree_ends(&mut cache.ends, &mut cache.open_tmp);
        self.fill_page_text_selects(&mut cache.selects);
        cache.caret_group.clear();
        cache.caret_group.reserve(nodes.len());
        cache.by_id.clear();
        let (mut by_id_built, mut cursor, mut has_non_contig) = (false, 0usize, false);
        let has_virtuals = !self.commit.virtuals.is_empty();
        let rels_dirty = tree_changed || text_changed || cache.prev.has_exiting;
        for (i, n) in nodes.iter().enumerate() {
            let parent = n.parent();
            let contiguous = parent.is_none_or(|p| i < cache.ends[p]);
            if !contiguous && let Some(p) = parent {
                has_non_contig = true;
                let mut anc = Some(p);
                while let Some(a) = anc && a < i {
                    if (cache.cur.nodes[a].flags & F_NON_CONTIG) != 0 { break; }
                    cache.cur.nodes[a].flags |= F_NON_CONTIG;
                    anc = nodes[a].parent();
                }
            }
            let entering = if contiguous { parent.map_or([0.0, 0.0], |p| cache.child_shift[p]) } else { [0.0, 0.0] };
            let up_pose = if contiguous { parent.map_or(root_pose, |p| cache.child_pose[p]) } else { root_pose };
            cache.expected_shift.push(entering);
            let anc_cg = parent.is_some_and(|p| contiguous && cache.caret_group[p]);
            cache.caret_group.push(if n.selection_group() { self.is_caret_browsing_node(n) } else { anc_cg });
            let is_exiting = has_exiting && self.subtree_exiting(i);
            let anc_gone = parent.is_some_and(|p| contiguous && (cache.cur.nodes[p].flags & F_SUBTREE_GONE) != 0);
            let gone = anc_gone || n.inert() || n.hidden() || is_exiting || n.vis.opacity <= 0.01 || n.a11y.hidden || (n.is_secure() && n.input.is_none());
            let mut flags = if gone { F_SUBTREE_GONE } else { 0 };
            let tspec = n.text_spec();
            if n.input.is_some() || n.has_help_cut_target() || n.has_live_range() || tspec.is_some_and(|t| t.cold.live.is_some()) { flags |= F_DYNAMIC; }
            if tspec.is_some_and(|t| t.positioned().is_some()) { flags |= F_POSITIONED_TEXT; }
            if self.node_has_mirror_relation(i, n, has_portal) { flags |= F_HAS_RELATION; }
            if has_virtuals {
                if self.commit.virtuals.contains_key(n.path.as_str()) { flags |= F_VIRTUAL_LIST; }
                if parent.is_some_and(|p| contiguous && (cache.cur.nodes[p].flags & F_VIRTUAL_LIST) != 0)
                    && !matches!(n.role(), "group" | "text")
                    && n.a11y.more.as_deref().and_then(|m| m.set).is_none()
                { flags |= F_VIRTUAL; }
            }
            if tspec.is_some() && n.key.as_deref().is_some_and(|k| k.starts_with("flow-")) {
                flags |= F_FLOW_WORD;
                if let Some(p) = parent && contiguous && nodes[p].key.is_none() { cache.cur.nodes[p].flags |= F_FLOW_WORD; }
            }
            let is_scroll_x = is_page && n.scroll_axes == ScrollAxes::X;
            if is_scroll_x || (!is_page && n.scroll.is_some() && n.input.is_none()) { flags |= F_SCROLLER; }
            if anc_cg || n.focus.caret_browsing { flags |= F_CARET_MAYBE; }
            let matched = if can_use_prev && contiguous && !n.is_moved_stub() {
                if cache.prev.nodes.get(cursor).is_some_and(|r| r.id == n.id) {
                    let o = cursor; cursor += 1; Some(o)
                } else {
                    if !by_id_built {
                        cache.by_id.reserve(cache.prev.nodes.len());
                        for (k, r) in cache.prev.nodes.iter().enumerate() { cache.by_id.insert(r.id, k as u32); }
                        by_id_built = true;
                    }
                    cache.by_id.get(&n.id).copied().map(|o| { cursor = o as usize + 1; o as usize })
                }
            } else { None };
            let (mut rect_bits, mut scroll_bits, mut c_shift, mut c_pose, mut geom) = ([0u32; 4], NO_SCROLL, entering, up_pose, 0u64);
            if !gone {
                let in_control = matched.is_some_and(|o| {
                    let pr = &cache.prev.nodes[o];
                    pr.items_start != NONE && (pr.inh.bits & INH_IN_CONTROL) != 0
                });
                let pushed = (flags & F_SCROLLER) != 0 && self.is_mirrored_scroller(i, is_page, in_control, modal_mask);
                let (rect, next_pose) = self.step_mirror_pose(i, up_pose, contiguous, entering, pushed, zoom, is_scroll_x);
                rect_bits = rect.map(f32::to_bits);
                c_pose = next_pose;
                if (flags & F_SCROLLER) != 0 {
                    (scroll_bits, c_shift) = self.scroll_step(i, n, is_page, zoom, entering, pushed);
                }
                if (flags & F_CARET_MAYBE) != 0 && tspec.is_some() && self.caret_browsing_host_of(i).is_some() { flags |= F_CARET_BROWSABLE; }
                let sel = cache.selects.get(i).copied().unwrap_or(false);
                let elided = crate::runtime::commit::inline::is_elided_inline_child(nodes, i);
                geom = self.web_node_geom_hash(i, n, is_page, sel, is_exiting, self.scene.contains(n.id), elided);
            }
            cache.child_shift.push(c_shift);
            cache.child_pose.push(c_pose);
            if let Some(o) = matched {
                cache.old[i] = o as u32;
                let prev_r = &cache.prev.nodes[o];
                let pp1 = prev_r.flags & F_PASS1_MASK;
                let clean = prev_r.epoch == n.epoch() && (pp1 & F_NON_CONTIG) == 0 && ((gone && (pp1 & F_SUBTREE_GONE) != 0)
                    || (!gone && (pp1 & F_SUBTREE_GONE) == 0 && ((flags ^ pp1) & !F_FLOW_WORD) == 0 && (flags & F_DYNAMIC) == 0
                        && !(rels_dirty && ((flags | pp1) & F_HAS_RELATION) != 0)
                        && !(tree_changed && ((flags | pp1) & F_VIRTUAL) != 0)
                        && rect_bits == prev_r.rect_bits && scroll_bits == prev_r.scroll_bits && geom == prev_r.geom_hash));
                cache.own_clean[i] = clean;
                cache.walk_clean[i] = clean;
            }
            cache.cur.nodes.push(CachedWebNode::new_p1(n.id, n.epoch(), parent.map_or(0, |p| i.saturating_sub(p) as u32), cache.ends[i] as u32, flags, rect_bits, scroll_bits, geom));
        }
        has_non_contig
    }

    /// Synchronizes `cache` with the current laid-out scene in three passes (per-node stamp &
    /// match, bottom-up subtree cleanliness, and top-down reuse/emission).
    pub(in super::super) fn sync_web_a11y_cache(&self, cache: &mut MirrorTreeCache) {
        std::mem::swap(&mut cache.prev, &mut cache.cur);
        cache.reused_spans.clear();
        cache.cur.nodes.clear();
        cache.cur.items.clear();
        cache.cur.inlines.clear();

        let nodes = &self.tree.nodes;
        let n_nodes = nodes.len();
        let (zoom, root_flow, root_lang, is_page, has_portal) = (self.zoom(), self.web_a11y_root_flow(), self.web_a11y_root_lang(), self.host.page.is_some(), self.tree.has_portal);
        let modal_mask = self.a11y_modal_mask();
        let (modal_active, has_exiting) = (modal_mask.is_some(), !self.scene.exiting().is_empty());
        let (commits, nodes_gen, live_text_gen, live_layout_gen) = (self.commit.commits, self.tree.nodes_gen(), self.frame.live_text_gen, self.frame.live_layout_gen);
        let global = GlobalStamp {
            zoom_bits: zoom.to_bits(), env_scale_bits: self.env.scale.to_bits(),
            page_offset_bits: self.page_offset().to_bits(), labels_epoch: crate::labels::epoch(),
            root_flow, root_lang, is_page, web_automation: self.host.web_automation,
            web_focus_default: self.commit.defaults.web_focus, has_portal,
        };
        cache.next_build_id = cache.next_build_id.wrapping_add(1).max(1);
        cache.cur.build_id = cache.next_build_id;
        cache.cur.global = global;
        cache.cur.commits = commits;
        cache.cur.nodes_gen = nodes_gen;
        cache.cur.live_text_gen = live_text_gen;
        cache.cur.live_layout_gen = live_layout_gen;
        cache.cur.modal_active = modal_active;
        cache.cur.has_exiting = has_exiting;

        let can_use_prev = cache.prev.build_id != 0 && cache.prev.global == global && !modal_active && !cache.prev.modal_active;
        let tree_changed = commits != cache.prev.commits || nodes_gen != cache.prev.nodes_gen;
        let text_changed = live_text_gen != cache.prev.live_text_gen;
        let layout_changed = live_layout_gen != cache.prev.live_layout_gen;
        let same_topology = can_use_prev && !tree_changed && !has_exiting && !cache.prev.has_exiting
            && !cache.prev.has_non_contig && cache.prev.nodes.len() == n_nodes && cache.ends.len() == n_nodes;

        cache.old.clear(); cache.old.resize(n_nodes, NONE);
        cache.own_clean.clear(); cache.own_clean.resize(n_nodes, false);
        cache.walk_clean.clear(); cache.walk_clean.resize(n_nodes, false);
        let root_pose = self.root_mirror_pose(is_page);
        cache.expected_shift.clear(); cache.expected_shift.reserve(n_nodes);
        cache.child_shift.clear(); cache.child_shift.reserve(n_nodes);
        cache.child_pose.clear(); cache.child_pose.reserve(n_nodes);
        cache.cur.nodes.reserve(n_nodes);

        // Pass 1: match `old[i]`, propagate scroll shifts and mirror poses, and stamp cleanliness.
        cache.cur.has_non_contig = if same_topology {
            self.scan_same_topology(cache, zoom, is_page, root_pose, text_changed, layout_changed);
            false
        } else {
            self.scan_general(cache, zoom, is_page, root_pose, modal_mask.as_ref(), has_portal, has_exiting, can_use_prev, tree_changed, text_changed)
        };

        // Pass 2: bottom-up subtree isomorphism & cleanliness propagation.
        if same_topology {
            for i in (0..n_nodes).rev() {
                if !cache.walk_clean[i] && let Some(p) = nodes[i].parent() { cache.walk_clean[p] = false; }
            }
        } else if can_use_prev {
            for i in (0..n_nodes).rev() {
                let o = cache.old[i];
                let non_contig = (cache.cur.nodes[i].flags & F_NON_CONTIG) != 0;
                if o == NONE || non_contig || (cache.prev.nodes[o as usize].end - o) != (cache.ends[i] as u32 - i as u32) {
                    cache.walk_clean[i] = false;
                    if non_contig { cache.own_clean[i] = false; }
                }
                if let Some(p) = nodes[i].parent() && i < cache.ends[p] {
                    let (up, op) = ((i - p) as u32, cache.old[p]);
                    let same_pos = o != NONE && op != NONE && op.checked_add(up) == Some(o) && cache.prev.nodes[o as usize].up == up;
                    if !same_pos || !cache.walk_clean[i] { cache.walk_clean[p] = false; }
                }
            }
        }

        // Pass 3: top-down walk reusing clean subtrees and clean descendant-independent containers.
        cache.child_inh.clear(); cache.child_inh.resize(n_nodes, WebInh::default());
        cache.open_stack.clear(); cache.scrollers.clear(); cache.rec_stack.clear();
        let root_inh = WebInh { bits: 0, parent_flow: root_flow, parent_lang: root_lang, anc_semantic_role: None };
        let (mut control_end, mut pose_dirty_end, mut last_flow_parent, mut inline, mut flow_gen, mut inline_gen) = (0usize, 0usize, None, None, 0u64, 0u64);
        #[cfg(test)]
        let mut stats = MirrorWalkStats { same_topology, ..Default::default() };

        let mut i = 0usize;
        while i < n_nodes {
            while cache.open_stack.last().is_some_and(|&(end, _)| i >= end) {
                let (_, host) = cache.open_stack.pop().unwrap();
                cache.cur.items[host].skip_len = (cache.cur.items.len() - host) as u32;
            }
            while cache.scrollers.last().is_some_and(|&(end, _)| i >= end) { cache.scrollers.pop(); }
            while cache.rec_stack.last().is_some_and(|r| i >= r.end) {
                let r = cache.rec_stack.pop().unwrap();
                close_web_node(nodes, &mut cache.cur, r, inline, inline_gen, flow_gen);
            }

            let (n, end) = (&nodes[i], cache.ends[i]);
            let parent = n.parent();
            let cur_in_control = i < control_end;
            let pose_clean = i >= pose_dirty_end;
            let outer_parent = cache.open_stack.last().map(|&(_, item)| item);
            let mut entering = parent.map_or(root_inh, |p| cache.child_inh[p]);
            entering.set(INH_IN_CONTROL, cur_in_control);
            let o = cache.old[i];

            if can_use_prev && o != NONE && pose_clean && (cache.walk_clean[i] || cache.own_clean[i]) {
                let ou = o as usize;
                let prev_r = cache.prev.nodes[ou];
                let shift_ok = same_shift(sum_shifts(&cache.scrollers), cache.expected_shift[i]);
                if cache.walk_clean[i] && prev_r.items_start != NONE && prev_r.inh == entering && shift_ok
                    && ((prev_r.flags | cache.cur.nodes[i].flags) & F_NO_REUSE_MASK) == 0
                {
                    let would_join = (prev_r.flags & F_INLINE_CANDIDATE) != 0
                        && inline.is_some_and(|l| l.item + 1 == cache.cur.items.len() && l.parent == n.parent()
                            && n.text_spec().is_some_and(|spec| {
                                let sel = spec.selectable || cache.selects.get(i).copied().unwrap_or(false);
                                let nl = (!n.is_secure() && !n.in_secure()).then(|| self.tree.tables.node_lang(n)).flatten().or(root_lang);
                                l.gap(n.target, spec.style, spec.case(), sel, n.flow(), nl).is_some()
                            }));
                    if !would_join {
                        let old_outer = u32_to_opt(prev_r.outer_parent);
                        let parent_same = parents_match(&cache.prev.items, &cache.cur.items, old_outer, outer_parent);
                        let (old_is, new_is, item_len) = copy_subtree(&cache.prev, &mut cache.cur, i, ou, end - i, old_outer, outer_parent);
                        push_reused_span(&mut cache.reused_spans, old_is, new_is, item_len, old_outer, outer_parent, parent_same);
                        if (prev_r.flags & F_CLEARS_FLOW) != 0 { last_flow_parent = None; flow_gen = flow_gen.wrapping_add(1); }
                        restore_inline(prev_r.end_inline, &cache.prev.inlines, i, n.parent(), new_is, &mut inline, &mut inline_gen);
                        #[cfg(test)] { stats.subtrees_reused += 1; stats.items_reused += item_len; }
                        i = end;
                        continue;
                    }
                }
                if cache.own_clean[i] && prev_r.items_start != NONE && prev_r.own_kind != OWN_NONE
                    && prev_r.own_items_end > prev_r.items_start && prev_r.inh == entering && shift_ok
                {
                    let (old_is, own_len) = (prev_r.items_start as usize, (prev_r.own_items_end - prev_r.items_start) as usize);
                    let (old_outer, new_is) = (u32_to_opt(prev_r.outer_parent), cache.cur.items.len());
                    let parent_same = parents_match(&cache.prev.items, &cache.cur.items, old_outer, outer_parent);
                    let open_rec = OpenRec { end, node: i, entry_inline_gen: inline_gen, entry_flow_gen: flow_gen };
                    for k in 0..own_len {
                        let old_ci = &cache.prev.items[old_is + k];
                        cache.cur.items.push(CachedItem {
                            item: Rc::clone(&old_ci.item), parent: if k == 0 { outer_parent } else { Some(new_is) },
                            key: Rc::clone(&old_ci.key), flow: old_ci.flow, lang: old_ci.lang, rev: old_ci.rev, owner: i as u32, skip_len: 1,
                        });
                    }
                    push_reused_span(&mut cache.reused_spans, old_is, new_is, 1, old_outer, outer_parent, parent_same);
                    if own_len > 1 {
                        // Emit reused custom-action buttons under the container itself so Tier-3
                        // order rebuilds never skip them when only the container is dirty.
                        push_reused_span(&mut cache.reused_spans, old_is + 1, new_is + 1, own_len - 1, Some(old_is), Some(new_is), true);
                    }
                    cache.open_stack.push((end, new_is));
                    if prev_r.own_kind == OWN_SCROLL_X { cache.scrollers.push((end, self.node_scroll_shift(i, true))); }
                    else if prev_r.own_kind == OWN_APP_SCROLL { cache.scrollers.push((end, self.node_scroll_shift(i, false))); }
                    last_flow_parent = None; flow_gen = flow_gen.wrapping_add(1);
                    if prev_r.own_kind == OWN_PRES_TEST_ID { inline = None; inline_gen = inline_gen.wrapping_add(1); }
                    let rec = &mut cache.cur.nodes[i];
                    (rec.items_start, rec.own_items_end, rec.outer_parent, rec.inh, rec.own_kind, rec.own_role) =
                        (new_is as u32, (new_is + own_len) as u32, opt_to_u32(outer_parent), entering, prev_r.own_kind, prev_r.own_role);
                    if i + 1 < end {
                        cache.child_inh[i] = self.step_web_child_inh(n, entering, prev_r.own_role, true, root_lang);
                        cache.rec_stack.push(open_rec);
                    } else {
                        close_web_node(nodes, &mut cache.cur, open_rec, inline, inline_gen, flow_gen);
                    }
                    #[cfg(test)] { stats.items_reused += own_len; }
                    i += 1;
                    continue;
                }
            }

            #[cfg(test)] { stats.nodes_visited += 1; }
            let cur_shift = sum_shifts(&cache.scrollers);
            let pass1_in_control = can_use_prev && o != NONE && {
                let pr = &cache.prev.nodes[o as usize];
                pr.items_start != NONE && (pr.inh.bits & INH_IN_CONTROL) != 0
            };
            let node_flags = cache.cur.nodes[i].flags;
            let need_repose = !pose_clean
                || !same_shift(cur_shift, cache.expected_shift[i])
                || ((node_flags & F_SCROLLER) != 0 && cur_in_control != pass1_in_control);
            let rect = if (node_flags & F_SUBTREE_GONE) != 0 {
                [0.0; 4]
            } else if need_repose {
                let contiguous = parent.is_none_or(|p| i < cache.ends[p]);
                let up_pose = if contiguous { parent.map_or(root_pose, |p| cache.child_pose[p]) } else { root_pose };
                let is_scroll_x = is_page && n.scroll_axes == ScrollAxes::X;
                let pushed = self.is_mirrored_scroller(i, is_page, cur_in_control, modal_mask.as_ref());
                let (r, c_pose) = self.step_mirror_pose(i, up_pose, contiguous, cur_shift, pushed, zoom, is_scroll_x);
                cache.child_pose[i] = c_pose;
                cache.cur.nodes[i].rect_bits = r.map(f32::to_bits);
                pose_dirty_end = pose_dirty_end.max(end);
                r
            } else {
                cache.cur.nodes[i].rect_bits.map(f32::from_bits)
            };
            let (items_start, open_before) = (cache.cur.items.len(), cache.open_stack.len());
            let open_rec = OpenRec { end, node: i, entry_inline_gen: inline_gen, entry_flow_gen: flow_gen };
            let (next_i, own_kind, merged, inline_candidate) = {
                let mut state = WalkState {
                    ends: &cache.ends, selects: &cache.selects, modal_mask: modal_mask.as_ref(),
                    open: &mut cache.open_stack, scrollers: &mut cache.scrollers,
                    control_end, last_flow_parent, inline, root_flow, root_lang, zoom,
                };
                let mut sink = CacheSink {
                    cur_items: &mut cache.cur.items, cur_nodes: &mut cache.cur.nodes,
                    reused_spans: &mut cache.reused_spans, next_rev: &mut cache.next_rev, key_buf: &mut cache.key_buf,
                    node_idx: i, own_kind: OWN_NONE, merged: false, inline_candidate: false,
                    flow_gen: &mut flow_gen, inline_gen: &mut inline_gen,
                    #[cfg(test)] items_rebuilt: &mut stats.items_rebuilt,
                    #[cfg(test)] items_reused: &mut stats.items_reused,
                };
                let next_i = self.emit_web_a11y_node(i, rect, &mut state, &mut sink);
                (control_end, last_flow_parent, inline) = (state.control_end, state.last_flow_parent, state.inline);
                (next_i, sink.own_kind, sink.merged, sink.inline_candidate)
            };
            let pushed_container = cache.open_stack.len() > open_before;
            let rec = &mut cache.cur.nodes[i];
            (rec.items_start, rec.own_items_end, rec.outer_parent, rec.inh, rec.own_kind) =
                (items_start as u32, cache.cur.items.len() as u32, opt_to_u32(outer_parent), entering, own_kind);
            if merged { rec.flags |= F_MERGED_INTO_PREV; }
            if inline_candidate { rec.flags |= F_INLINE_CANDIDATE; }
            if next_i < end {
                let own_role = self.a11y_role(i);
                cache.cur.nodes[i].own_role = own_role;
                cache.child_inh[i] = self.step_web_child_inh(n, entering, own_role, pushed_container, root_lang);
                cache.rec_stack.push(open_rec);
            } else {
                close_web_node(nodes, &mut cache.cur, open_rec, inline, inline_gen, flow_gen);
            }
            i = next_i;
        }
        while let Some((_, host)) = cache.open_stack.pop() {
            cache.cur.items[host].skip_len = (cache.cur.items.len() - host) as u32;
        }
        while let Some(r) = cache.rec_stack.pop() {
            close_web_node(nodes, &mut cache.cur, r, inline, inline_gen, flow_gen);
        }
        cache.scrollers.clear();

        let unchanged = can_use_prev && covers_all_unchanged(cache.prev.items.len(), cache.cur.items.len(), &cache.reused_spans);
        cache.unchanged = unchanged;
        cache.update_has_dup_keys(can_use_prev, unchanged);
        if !unchanged || cache.content_id == 0 { cache.content_id = cache.content_id.wrapping_add(1).max(1); }
        #[cfg(test)] { stats.unchanged = unchanged; cache.last_stats = stats; }
        cache.release_oversized_scratch();
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
