//! Telling elements where layout and drawing put them: `El::on_layout`, `El::on_screen_layout`,
//! `El::on_drawn_layout` and `El::drawn_rect_into`.
use std::hash::{Hash, Hasher};

use super::*;

pub(crate) mod coalesce;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use coalesce::{ObserverBatch, ObserverScope, cached_laid_out_tree};
use coalesce::{capture_all_scrolls, exact_all_scrolls_match, scroll_offset_bits};

#[derive(Default)]
struct LayoutGate {
    active: bool,
    commit_gen: u64,
    nodes_gen: u64,
    meta_nodes_gen: u64,
    retained_splices: u64,
    same_topo_rebuilds: u64,
    no_exiting: bool,
    live_layout_gen: u64,
    scale_bits: u32,
    origin_bits: (u32, u32),
    zoom_bits: u32,
    viewport_bits: (u32, u32),
    quiet: bool,
    observer_count: usize,
    observer_sig: u64,
    has_any_above: bool,
    has_any_sticky_or_virtual: bool,
    has_any_non_scroll_entry: bool,
    /// Distinct scrollports enclosing at least one observer, paired with their exact last-seen
    /// `(offset.to_bits(), x.shift().to_bits())`.
    scrollports: Vec<(NodeId, (u64, u64))>,
    /// Exact snapshot of all active `scroll.scrolls` entries, maintained only when
    /// `has_any_above` is true so `above`-anchored observers detect any anchor scroll exactly.
    all_scrolls: Vec<(NodeId, (u64, u64))>,
    /// Reusable per-scrollport moved flags aligned with `scrollports`.
    scroll_moved: Vec<bool>,
    /// Flat indices into `scrollports` for each observer.
    obs_scrolls: Vec<u32>,
    /// Per-observer `(start, len, has_above)` into `obs_scrolls`, parallel to `observers`.
    obs_spans: Vec<(u32, u16, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DrawnEntry {
    rect: Option<[u32; 4]>,
    springing: bool,
}

#[derive(Default)]
struct DrawnGate {
    active: bool,
    commit_gen: u64,
    nodes_gen: u64,
    retained_splices: u64,
    same_topo_rebuilds: u64,
    no_exiting: bool,
    live_layout_gen: u64,
    scale_bits: u32,
    quiet: bool,
    observer_sig: u64,
    entries: Vec<DrawnEntry>,
    /// Reusable per-pass memo for `node_self_springing` (0 = unseen, 1 = false, 2 = true).
    spring_memo: Vec<u8>,
    /// Node indices written into `spring_memo` during the current pass, cleared in O(touched).
    spring_touched: Vec<u32>,
}

/// Compact identity + epoch (+ optional target-rect) signature across an observer list so
/// isolated `CommitKind::Retained` splices that touch zero observers keep observer gates valid.
#[inline]
#[doc(hidden)] pub fn observer_nodes_sig(
    observers: &[usize],
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    include_target: bool,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    observers.len().hash(&mut h);
    for &i in observers {
        let n = tree.node(i);
        n.id.0.hash(&mut h);
        n.epoch.hash(&mut h);
        if include_target {
            geom.target_of(n, geom.origin(i)).map(f32::to_bits).hash(&mut h);
            let (w, nh) = geom.size(n); (w.to_bits(), nh.to_bits()).hash(&mut h);
        }
    }
    h.finish()
}

/// Cached per-frame observer stamps used to skip `report_layout`, `report_drawn`, and
/// `report_visible` `HashMap` rebuilds on frames whose observer inputs did not change.
#[derive(Default)]
#[doc(hidden)] pub struct ReportGates {
    layout: LayoutGate,
    screen: LayoutGate,
    drawn: DrawnGate,
    #[doc(hidden)] pub visible: crate::runtime::visible::VisibleGate,
    pub(super) bounds_fired: rune_core::fx::FxHashMap<NodeId, ([f32; 4], crate::el::layout_watch::LayoutBounds, u32)>,
    same_topo_rebuilds: u64,
    last_commit_nodes_gen: u64,
    clean_prev_commit: u64,
    clean_commit: u64,
    clean_prefix: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub layout_passes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub screen_layout_passes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub drawn_passes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub visible_passes: usize,
}

impl ReportGates {
    #[inline]
    fn layout_gate(&self, screen: bool) -> &LayoutGate {
        if screen { &self.screen } else { &self.layout }
    }

    #[inline]
    fn layout_gate_mut(&mut self, screen: bool) -> &mut LayoutGate {
        if screen { &mut self.screen } else { &mut self.layout }
    }

    #[inline] #[doc(hidden)] pub fn note_commit(&mut self, prev_commit: u64, cur_nodes_gen: u64, same_id_topo: bool, is_rebuild: bool, is_retained: bool, clean_prefix: usize) {
        self.last_commit_nodes_gen = cur_nodes_gen;
        if same_id_topo && is_rebuild { self.same_topo_rebuilds = self.same_topo_rebuilds.wrapping_add(1); }
        if is_retained || same_id_topo { (self.clean_prev_commit, self.clean_commit, self.clean_prefix) = (prev_commit, prev_commit.wrapping_add(1), clean_prefix); } else { self.clean_prefix = 0; }
    }
    #[inline] #[doc(hidden)] pub fn same_topo_rebuilds(&self) -> u64 { self.same_topo_rebuilds }
    #[inline] #[doc(hidden)] pub fn same_topo_only(&self, commit_delta: u64, retained_delta: u64, gate_same_topo: u64, cur_nodes_gen: u64) -> bool {
        commit_delta != 0 && retained_delta == 0 && self.last_commit_nodes_gen == cur_nodes_gen && self.same_topo_rebuilds.wrapping_sub(gate_same_topo) == commit_delta
    }
    #[inline] #[doc(hidden)] pub fn clean_prefix_for(&self, prev_commit: u64, cur_commit: u64, cur_nodes_gen: u64) -> usize {
        if self.clean_prev_commit == prev_commit && self.clean_commit == cur_commit && self.last_commit_nodes_gen == cur_nodes_gen { self.clean_prefix } else { 0 }
    }

    /// Trims oversized observer-input scratch buffers at rest without discarding active entries.
    #[doc(hidden)] pub fn rest(&mut self) {
        for g in [&mut self.layout, &mut self.screen] {
            crate::runtime::rest::shrink_vec(&mut g.scrollports, 16);
            crate::runtime::rest::shrink_vec(&mut g.all_scrolls, 16);
            crate::runtime::rest::shrink_vec(&mut g.scroll_moved, 16);
            crate::runtime::rest::shrink_vec(&mut g.obs_scrolls, 32);
            crate::runtime::rest::shrink_vec(&mut g.obs_spans, 32);
        }
        crate::runtime::rest::shrink_vec(&mut self.drawn.entries, 32);
        crate::runtime::rest::shrink_vec(&mut self.drawn.spring_memo, 32);
        crate::runtime::rest::shrink_vec(&mut self.drawn.spring_touched, 32);
        crate::runtime::rest::shrink_vec(&mut self.visible.entries, 32);
        crate::runtime::rest::shrink_vec(&mut self.visible.meta, 32);
        crate::runtime::rest::shrink_vec(&mut self.visible.changed, 32);
    }
}

impl RuntimeCore {
    /// Queues `on_layout` and `on_screen_layout` for elements whose laid-out rect changed (or
    /// that were just laid out); true when it queued any, so the host draws a delivery frame.
    #[inline]
    #[doc(hidden)] pub fn report_layout(&mut self) -> bool {
        let lists = self.node_lists();
        let has_layout = !lists.on_layout.is_empty() || !self.commit.layout_fired_empty(false);
        let has_screen = !lists.on_screen_layout.is_empty() || !self.commit.layout_fired_empty(true);
        let has_bounds = !self.tree.report_gates.bounds_fired.is_empty()
            || lists.on_layout.iter().any(|&i| self.tree.get_node(i).is_some_and(|n| n.handlers.get().and_then(|h| h.rare_get()).is_some_and(|r| r.on_layout_bounds.is_some())));
        if !has_layout && !has_screen && !has_bounds { return false; }
        let quiet = !self.layout_feedback_open();
        let mut queued = false;
        if has_layout { queued |= self.report_rects(quiet, false); }
        if has_bounds { queued |= self.report_layout_bounds(quiet); }
        if has_screen { queued |= self.report_rects(quiet, true); }
        queued
    }

    /// The host's window content moved to `origin`, its top-left in global screen points.
    /// Queues `on_screen_layout` for the elements that moved with it; true when it queued any,
    /// so the host draws a frame to deliver them. A window move is outside feedback, like a
    /// scroll, so it reopens layout feedback (see the module docs).
    #[doc(hidden)] pub fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        if !self.host.set_window_origin(origin) {
            return false;
        }
        self.commit.step_feedback(FeedbackEvent::Reopened);
        self.report_rects(false, true)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn eval_drawn_observer(
        &mut self,
        i: usize,
        scale: u32,
        quiet: bool,
        old: Option<([f32; 4], [f32; 4], u32)>,
        spring_memo: &mut Vec<u8>,
        spring_touched: &mut Vec<u32>,
        queued: &mut bool,
    ) -> (Option<([f32; 4], [f32; 4], u32)>, bool) {
        if self.subtree_exiting(i) { return (None, false); }
        let Some(drawn) = self.paint.drawn.get(i).map(|&d| self.spatial_offset_xywh(i, d)) else { return (None, false) };
        if self.rect_springing_memo(i, spring_memo, spring_touched) { return (old, true); }
        let laid = self.tree.static_layout(self.geom(), i);
        let rect_moved = moved(old.map(|o| o.0), Some(drawn));
        let scale_changed = old.is_some_and(|o| o.2 != scale);
        if !rect_moved && !scale_changed { return (Some(old.unwrap_or((drawn, laid, scale))), false); }
        let external = rect_moved && old.is_some_and(|(_, l, _)| !moved(Some(l), Some(laid)));
        if quiet && !external { return (Some((drawn, laid, scale)), false); }
        self.frame
            .queue
            .push(Action::DrawnLayout(self.tree.node(i).path.clone(), drawn, external));
        *queued = true;
        (Some((drawn, laid, scale)), false)
    }

    /// Queues `on_drawn_layout` for elements whose drawn rect moved or whose display scale
    /// changed since it last reported, once their own and their ancestors' springs rest. A move
    /// its laid-out rect explains is layout feedback and falls quiet with the rest of it; one it
    /// doesn't (a live value) always reports, as scrolling reopens feedback. True when it queued
    /// any.
    #[inline]
    #[doc(hidden)] pub fn report_drawn(&mut self) -> bool {
        if (!self.tree.has_drawn_layout() || self.node_lists().on_drawn_layout.is_empty()) && self.commit.drawn_fired_empty() { return false; }
        self.report_drawn_active()
    }
    #[inline(never)]
    fn report_drawn_active(&mut self) -> bool {
        let observers = self.node_lists();
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let same_topo_rebuilds = self.tree.report_gates.same_topo_rebuilds;
        let no_exiting = self.scene.exiting().is_empty() && self.tree.exiting_slots().is_empty();
        let live_layout_gen = self.frame.live_layout_gen;
        let quiet = !self.layout_feedback_open();
        let scale = self.env.scale.to_bits();
        let mut cached_sig: Option<u64> = None;
        let (exact_tree, base_ok) = {
            let gates = &self.tree.report_gates;
            let gate = &gates.drawn;
            let exact = gate.commit_gen == commit_gen && gate.nodes_gen == nodes_gen;
            let base = gate.active
                && gate.live_layout_gen == live_layout_gen
                && gate.scale_bits == scale
                && gate.quiet == quiet
                && gate.entries.len() == observers.on_drawn_layout.len();
            if base && !exact {
                let delta = commit_gen.wrapping_sub(gate.commit_gen);
                let ret_delta = retained_splices.wrapping_sub(gate.retained_splices);
                let kind_ok = delta != 0
                    && (delta == ret_delta
                        || gates.same_topo_only(delta, ret_delta, gate.same_topo_rebuilds, nodes_gen));
                let skip_hit = no_exiting
                    && gate.no_exiting
                    && kind_ok
                    && gate.entries.iter().all(|e| !e.springing)
                    && *cached_sig.get_or_insert_with(|| observer_nodes_sig(&observers.on_drawn_layout, &self.tree, self.geom(), true)) == gate.observer_sig
                    && observers.on_drawn_layout.iter().zip(&gate.entries)
                        .all(|(&i, e)| self.paint.drawn.get(i).map(|&r| self.spatial_offset_xywh(i, r).map(f32::to_bits)) == e.rect);
                if skip_hit {
                    let gate = &mut self.tree.report_gates.drawn;
                    gate.commit_gen = commit_gen;
                    gate.nodes_gen = nodes_gen;
                    gate.retained_splices = retained_splices;
                    gate.same_topo_rebuilds = same_topo_rebuilds;
                    return false;
                }
            }
            (exact, base)
        };
        if base_ok && exact_tree {
            let any_dirty = observers.on_drawn_layout.iter().zip(&self.tree.report_gates.drawn.entries)
                .any(|(&i, e)| e.springing || self.paint.drawn.get(i).map(|&r| self.spatial_offset_xywh(i, r).map(f32::to_bits)) != e.rect);
            if !any_dirty { return false; }
            #[cfg(any(test, feature = "test-helpers"))]
            { self.tree.report_gates.drawn_passes += 1; }
            let mut entries = std::mem::take(&mut self.tree.report_gates.drawn.entries);
            let mut spring_memo = std::mem::take(&mut self.tree.report_gates.drawn.spring_memo);
            let mut spring_touched =
                std::mem::take(&mut self.tree.report_gates.drawn.spring_touched);
            let batch = coalesce::ObserverBatch::begin(
                &self.frame.queue,
                self.tree.node_index.is_synced_len(self.tree.live_len()),
                coalesce::ObserverScope::DrawnLayout,
            );
            let mut queued = false;
            for (k, &i) in observers.on_drawn_layout.iter().enumerate() {
                let cur_rect = self.paint.drawn.get(i).map(|&r| self.spatial_offset_xywh(i, r).map(f32::to_bits));
                if !entries[k].springing && cur_rect == entries[k].rect {
                    continue;
                }
                entries[k].rect = cur_rect;
                let id = self.tree.node(i).id;
                let old = self.commit.drawn_fired_get(id);
                let (next, springing) = self.eval_drawn_observer(i, scale, quiet, old, &mut spring_memo, &mut spring_touched, &mut queued);
                entries[k].springing = springing;
                match next {
                    Some(val) => self.commit.drawn_fired_insert(id, val),
                    None => self.commit.drawn_fired_remove(id),
                }
            }
            batch.finish(&mut self.frame.queue);
            for &idx in &spring_touched {
                spring_memo[idx as usize] = 0;
            }
            spring_touched.clear();
            let gate = &mut self.tree.report_gates.drawn;
            gate.entries = entries;
            gate.spring_memo = spring_memo;
            gate.spring_touched = spring_touched;
            return queued;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { self.tree.report_gates.drawn_passes += 1; }
        let mut entries = std::mem::take(&mut self.tree.report_gates.drawn.entries);
        let mut spring_memo = std::mem::take(&mut self.tree.report_gates.drawn.spring_memo);
        let mut spring_touched = std::mem::take(&mut self.tree.report_gates.drawn.spring_touched);
        entries.clear();
        let batch = coalesce::ObserverBatch::begin(
            &self.frame.queue,
            self.tree.node_index.is_synced_len(self.tree.live_len()),
            coalesce::ObserverScope::DrawnLayout,
        );
        let mut queued = false;
        let (last, mut fired) = self.commit.take_drawn_fired();
        for &i in &observers.on_drawn_layout {
            let cur_rect = self.paint.drawn.get(i).map(|&r| self.spatial_offset_xywh(i, r).map(f32::to_bits));
            let id = self.tree.node(i).id;
            let old = last.get(&id).copied();
            let (next, springing) = self.eval_drawn_observer(i, scale, quiet, old, &mut spring_memo, &mut spring_touched, &mut queued);
            if let Some(val) = next {
                fired.insert(id, val);
            }
            entries.push(DrawnEntry { rect: cur_rect, springing });
        }
        batch.finish(&mut self.frame.queue);
        for &idx in &spring_touched {
            spring_memo[idx as usize] = 0;
        }
        spring_touched.clear();
        self.commit.set_drawn_fired(fired, last);
        let observer_sig = cached_sig.unwrap_or_else(|| {
            observer_nodes_sig(&observers.on_drawn_layout, &self.tree, self.geom(), true)
        });
        let gate = &mut self.tree.report_gates.drawn;
        gate.active = true;
        gate.commit_gen = commit_gen;
        gate.nodes_gen = nodes_gen;
        gate.retained_splices = retained_splices;
        gate.same_topo_rebuilds = same_topo_rebuilds;
        gate.no_exiting = no_exiting;
        gate.live_layout_gen = live_layout_gen;
        gate.scale_bits = scale;
        gate.quiet = quiet;
        gate.observer_sig = observer_sig;
        gate.entries = entries;
        gate.spring_memo = spring_memo;
        gate.spring_touched = spring_touched;
        queued
    }

    /// Writes each element's drawn rect to its `El::drawn_rect_into` value, on every frame it
    /// moves (scrolls, glides and springs included), with no handler and no commit. True when
    /// one this window binds changed, so the next frame shows what follows it.
    #[doc(hidden)] pub fn write_drawn_rects(&mut self) -> bool {
        if !self.tree.has_drawn_layout() {
            return false;
        }
        let lists = self.node_lists();
        if lists.drawn_rect.is_empty() && lists.reveal_caret.is_empty() {
            return false;
        }
        let mut wrote = false;
        for &i in &lists.drawn_rect {
            let Some(h) = self.tree.node(i).handlers.get() else {
                continue;
            };
            let Some(live) = h.drawn_rect.as_ref() else {
                continue;
            };
            if let Some(drawn) = self.paint.drawn.get(i).map(|&d| self.spatial_offset_xywh(i, d))
                && !self.subtree_exiting(i)
            {
                // A read-only measurement has no follower to repaint. An
                // unrelated pending live value must not keep a settled frame awake.
                wrote |= live.set(drawn) && live.source.has_active_subscribers();
                if let Some(lw_live) = h.drawn_layout_width.as_ref() {
                    let t = self.node_target(i);
                    wrote |= lw_live.set((t[2] - t[0]).max(0.0)) && lw_live.source.has_active_subscribers();
                }
            }
        }
        for &i in &lists.reveal_caret {
            self.ensure_text_layouts_in_subtree(i);
            let Some(rect) = self.reveal_caret_of_node(i) else {
                continue;
            };
            if let Some(live) = self.tree.node(i)
                .handlers
                .get()
                .and_then(|h| h.reveal_caret.as_ref())
            {
                wrote |= live.set(rect) && live.source.has_active_subscribers();
            }
        }
        wrote && self.live_pending()
    }

    #[inline]
    fn node_self_springing(&self, p: usize) -> bool {
        let store = self.scene.store();
        let id = self.tree.node(p).id;
        store.is_animating(id, prop::FRAME)
            || store.is_animating(id, prop::TRAVEL)
            || store.is_animating(id, prop::PRESENCE)
            || store.is_animating(id, prop::OFFSET)
            || store.is_animating(id, prop::SCALE)
            || store.is_animating(id, P_PRESS_SCALE)
            || store.is_animating(id, P_PRESS_SCALE_Y)
            || store.is_animating(id, P_HOVER_SCALE)
            || store.is_animating(id, P_GROUP_SCALE)
            || store.is_animating(id, P_PRESS_OX)
            || store.is_animating(id, P_PRESS_OY)
            || store.is_animating(id, P_SCALE)
            || store.is_animating(id, P_W_FRAC)
            || store.is_animating(id, P_H_FRAC)
            || store.is_animating(id, P_LIVE_W)
            || store.is_animating(id, P_LIVE_H)
            || store.is_animating(id, prop::ROTATION)
            || store.is_animating(id, P_ROTATE_Y)
            || store.is_animating(id, P_ROTATE_X)
            || self.motion.grows.get(&id).is_some_and(|g| g.moving())
            || self.motion.stacks.get(&id).is_some_and(|s| s.moving)
            || self
                .scroll
                .scrolls
                .get(&id)
                .is_some_and(|s| s.slack.height() != 0.0 || s.glide().is_some())
    }

    fn rect_springing_memo(
        &self,
        i: usize,
        memo: &mut Vec<u8>,
        touched: &mut Vec<u32>,
    ) -> bool {
        let n = self.tree.node(i);
        if !self.motion.flights().is_empty()
            && self
                .motion
                .flights()
                .iter()
                .any(|f| f.lands(&n.path, n.key.as_deref()))
        {
            return true;
        }
        if memo.len() < self.tree.slot_cap() {
            memo.resize(self.tree.slot_cap(), 0);
        }
        for p in anchor::anchor_ancestors_tree(&self.tree, i) {
            let cached = memo[p];
            if cached != 0 {
                if cached == 2 {
                    return true;
                }
                continue;
            }
            let s = self.node_self_springing(p);
            memo[p] = if s { 2 } else { 1 };
            touched.push(p as u32);
            if s {
                return true;
            }
        }
        false
    }

    /// Whether a spring is moving node `i`'s drawn rect: its own, its anchor's, or an ancestor's.
    #[doc(hidden)] pub fn rect_springing(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        self.motion
            .flights()
            .iter()
            .any(|f| f.lands(&n.path, n.key.as_deref()))
            || anchor::anchor_ancestors_tree(&self.tree, i).any(|p| self.node_self_springing(p))
    }

    fn rebuild_layout_scrollports(
        tree: &types::TreeState,
        scrolls: &HashMap<NodeId, ScrollState>,
        observers: &[usize],
        gate: &mut LayoutGate,
    ) {
        gate.scrollports.clear();
        gate.obs_scrolls.clear();
        gate.obs_spans.clear();
        gate.has_any_above = false;
        gate.has_any_sticky_or_virtual = false;
        gate.has_any_non_scroll_entry = false;
        for &i in observers {
            let start = gate.obs_scrolls.len() as u32;
            let mut has_above = false;
            let mut cur = Some(i);
            while let Some(p) = cur {
                let pn = tree.node(p);
                if pn.above.is_some() {
                    has_above = true;
                }
                if pn.sticky.is_some() || pn.virtual_list() { gate.has_any_sticky_or_virtual = true; }
                if p != i && (pn.scroll.is_some() || scrolls.contains_key(&pn.id)) {
                    if pn.scroll.is_none() {
                        gate.has_any_non_scroll_entry = true;
                    }
                    let sp_idx = match gate.scrollports.iter().position(|&(id, _)| id == pn.id) {
                        Some(pos) => pos as u32,
                        None => {
                            let pos = gate.scrollports.len() as u32;
                            gate.scrollports
                                .push((pn.id, scroll_offset_bits(scrolls, pn.id)));
                            pos
                        }
                    };
                    if gate.obs_scrolls.len() as u32 - start < u16::MAX as u32 {
                        gate.obs_scrolls.push(sp_idx);
                    } else {
                        has_above = true;
                    }
                }
                cur = pn.parent();
            }
            gate.has_any_above |= has_above;
            let len = (gate.obs_scrolls.len() as u32 - start) as u16;
            gate.obs_spans.push((start, len, has_above));
        }
        if gate.has_any_above { capture_all_scrolls(scrolls, &mut gate.all_scrolls); } else { gate.all_scrolls.clear(); }
    }

    /// Verifies that every observer's ancestor chain on a `same_id_topo` rebuild remains free of
    /// `above`, `sticky`, and active `virtual_list` modifiers and matches `gate.obs_scrolls` in order.
    fn same_topo_layout_ancestors_ok(tree: &types::TreeState, scrolls: &HashMap<NodeId, ScrollState>, observers: &[usize], gate: &LayoutGate, has_sticky: bool, has_virtuals: bool) -> bool {
        for (idx, &i) in observers.iter().enumerate() {
            let (start, len, _) = gate.obs_spans[idx];
            let span = &gate.obs_scrolls[start as usize..start as usize + len as usize];
            let (mut seen, mut cur) = (0usize, Some(i));
            while let Some(p) = cur {
                let pn = tree.node(p);
                if pn.above.is_some() || (has_sticky && pn.sticky.is_some()) || (has_virtuals && pn.virtual_list()) { return false; }
                if p != i && (pn.scroll.is_some() || scrolls.contains_key(&pn.id)) {
                    if pn.scroll.is_none() || span.get(seen).is_none_or(|&sp| gate.scrollports[sp as usize].0 != pn.id) { return false; }
                    seen += 1;
                }
                cur = pn.parent();
            }
            if seen != span.len() { return false; }
        }
        true
    }

    /// Queues `on_layout`, or `on_screen_layout` when `screen`, for rects that moved (or, for
    /// `on_layout`, whose display scale changed); true when it queued any.
    #[inline(never)]
    fn report_rects(&mut self, quiet: bool, screen: bool) -> bool {
        let lists = self.node_lists();
        let observers = if screen { &lists.on_screen_layout } else { &lists.on_layout };
        if observers.is_empty() && self.commit.layout_fired_empty(screen) { return false; }
        let ((ox, oy), k) = if screen { (self.host.window_origin(), self.host.zoom()) } else { ((0.0, 0.0), 1.0) };
        let scope = if screen { coalesce::ObserverScope::ScreenLayout } else { coalesce::ObserverScope::Layout };
        let scale = self.env.scale.to_bits();
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let same_topo_rebuilds = self.tree.report_gates.same_topo_rebuilds;
        let no_exiting = self.scene.exiting().is_empty() && self.tree.exiting_slots().is_empty();
        let live_layout_gen = self.frame.live_layout_gen;
        let origin_bits = (ox.to_bits(), oy.to_bits());
        let zoom_bits = k.to_bits();
        let viewport_bits = (self.viewport.0.to_bits(), self.viewport.1.to_bits());
        let mut cached_sig: Option<u64> = None;

        let (static_same, exact_tree, meta_ready) = {
            let gate = self.tree.report_gates.layout_gate(screen);
            let s_same = gate.active
                && gate.live_layout_gen == live_layout_gen
                && gate.scale_bits == scale
                && gate.origin_bits == origin_bits
                && gate.zoom_bits == zoom_bits
                && gate.viewport_bits == viewport_bits
                && gate.quiet == quiet;
            (
                s_same,
                gate.commit_gen == commit_gen && gate.nodes_gen == nodes_gen,
                gate.meta_nodes_gen == nodes_gen && gate.obs_spans.len() == observers.len(),
            )
        };

        if static_same && exact_tree {
            if meta_ready {
                let (any_moved, above_dirty) = {
                    let gate = self.tree.report_gates.layout_gate_mut(screen);
                    gate.scroll_moved.clear();
                    let mut any = false;
                    for (sp_id, prev_off) in &mut gate.scrollports {
                        let cur_off = scroll_offset_bits(&self.scroll.scrolls, *sp_id);
                        let m = cur_off != *prev_off;
                        *prev_off = cur_off;
                        gate.scroll_moved.push(m);
                        any |= m;
                    }
                    let above_moved = if gate.has_any_above
                        && !exact_all_scrolls_match(&self.scroll.scrolls, &gate.all_scrolls)
                    {
                        capture_all_scrolls(&self.scroll.scrolls, &mut gate.all_scrolls);
                        true
                    } else {
                        false
                    };
                    (any, above_moved)
                };
                if !any_moved && !above_dirty { return false; }
                #[cfg(any(test, feature = "test-helpers"))]
                if screen { self.tree.report_gates.screen_layout_passes += 1; } else { self.tree.report_gates.layout_passes += 1; }
                let has_sticky = self.tree.has_sticky;
                let has_virtuals = !self.commit.virtuals.is_empty();
                let gate = self.tree.report_gates.layout_gate_mut(screen);
                let can_cache = !gate.has_any_non_scroll_entry && !has_sticky && !has_virtuals;
                let obs_spans = std::mem::take(&mut gate.obs_spans);
                let obs_scrolls = std::mem::take(&mut gate.obs_scrolls);
                let scroll_moved = std::mem::take(&mut gate.scroll_moved);
                let scrollports = std::mem::take(&mut gate.scrollports);
                let batch = coalesce::ObserverBatch::begin(
                    &self.frame.queue,
                    self.tree.node_index.is_synced_len(self.tree.live_len()),
                    scope,
                );
                let mut queued = false;
                for (idx, &i) in observers.iter().enumerate() {
                    let (start, len, has_above) = obs_spans[idx];
                    let span = &obs_scrolls[start as usize..start as usize + len as usize];
                    let affected = (above_dirty && has_above)
                        || span.iter().any(|&sp| scroll_moved[sp as usize]);
                    if !affected {
                        continue;
                    }
                    let id = self.tree.node(i).id;
                    let old = self.commit.layout_fired_get(screen, id);
                    let laid = (can_cache && !has_above).then(|| {
                        coalesce::cached_laid_out_tree(
                            self.geom(),
                            self.tree.node(i),
                            i,
                            span,
                            &scrollports,
                        )
                    });
                    match self.eval_layout_observer(
                        i, screen, quiet, ox, oy, k, scale, old, laid, &mut queued,
                    ) {
                        Some(val) => self.commit.layout_fired_insert(screen, id, val),
                        None => self.commit.layout_fired_remove(screen, id),
                    }
                }
                batch.finish(&mut self.frame.queue);
                let gate = self.tree.report_gates.layout_gate_mut(screen);
                gate.obs_spans = obs_spans;
                gate.obs_scrolls = obs_scrolls;
                gate.scroll_moved = scroll_moved;
                gate.scrollports = scrollports;
                return queued;
            } else {
                // Exact tree after a retained_hit shifted node indices: if exact enclosing
                // scrollport offsets (and all_scrolls when any observer is anchored) match, skip.
                let gate = self.tree.report_gates.layout_gate(screen);
                let exact_scrolls = gate
                    .scrollports
                    .iter()
                    .all(|&(id, prev)| scroll_offset_bits(&self.scroll.scrolls, id) == prev)
                    && (!gate.has_any_above
                        || exact_all_scrolls_match(&self.scroll.scrolls, &gate.all_scrolls));
                if exact_scrolls {
                    return false;
                }
            }
        } else if static_same {
            let (gate_hit, keep_meta) = {
                let gates = &self.tree.report_gates;
                let gate = gates.layout_gate(screen);
                let delta = commit_gen.wrapping_sub(gate.commit_gen);
                let ret_delta = retained_splices.wrapping_sub(gate.retained_splices);
                let retained_ok = delta != 0 && delta == ret_delta;
                let same_topo_ok = !retained_ok
                    && gates.same_topo_only(delta, ret_delta, gate.same_topo_rebuilds, nodes_gen)
                    && gate.meta_nodes_gen == gate.nodes_gen
                    && gate.obs_spans.len() == observers.len()
                    && !gate.has_any_sticky_or_virtual;
                let hit = no_exiting
                    && gate.no_exiting
                    && (retained_ok || same_topo_ok)
                    && gate.observer_count == observers.len()
                    && !gate.has_any_above
                    && gate.scrollports.iter().all(|&(id, prev)| scroll_offset_bits(&self.scroll.scrolls, id) == prev)
                    && *cached_sig.get_or_insert_with(|| observer_nodes_sig(observers, &self.tree, self.geom(), true)) == gate.observer_sig
                    && if same_topo_ok {
                        Self::same_topo_layout_ancestors_ok(&self.tree, &self.scroll.scrolls, observers, gate, self.tree.has_sticky, !self.commit.virtuals.is_empty())
                    } else {
                        !self.tree.has_above || observers.iter().all(|&i| std::iter::successors(Some(i), |&p| self.tree.node(p).parent()).all(|p| self.tree.node(p).above.is_none()))
                    };
                let keep_meta = same_topo_ok
                    || (gate.meta_nodes_gen == gate.nodes_gen && {
                        let cp = gates.clean_prefix_for(gate.commit_gen, commit_gen, nodes_gen);
                        cp > 0 && observers.iter().all(|&i| i < cp)
                    });
                (hit, keep_meta)
            };
            if gate_hit {
                let gate = self.tree.report_gates.layout_gate_mut(screen);
                gate.commit_gen = commit_gen;
                gate.nodes_gen = nodes_gen;
                if keep_meta { gate.meta_nodes_gen = nodes_gen; }
                gate.retained_splices = retained_splices;
                gate.same_topo_rebuilds = same_topo_rebuilds;
                return false;
            }
        }

        let observer_sig = cached_sig.unwrap_or_else(|| observer_nodes_sig(observers, &self.tree, self.geom(), true));
        #[cfg(any(test, feature = "test-helpers"))]
        if screen { self.tree.report_gates.screen_layout_passes += 1; } else { self.tree.report_gates.layout_passes += 1; }
        let (last, mut fired) = self.commit.take_layout_fired(screen);
        let batch = coalesce::ObserverBatch::begin(
            &self.frame.queue,
            self.tree.node_index.is_synced_len(self.tree.live_len()),
            scope,
        );
        let mut queued = false;
        for &i in observers {
            let id = self.tree.node(i).id;
            let old = last.get(&id).copied();
            if let Some(val) = self.eval_layout_observer(
                i, screen, quiet, ox, oy, k, scale, old, None, &mut queued,
            ) {
                fired.insert(id, val);
            }
        }
        batch.finish(&mut self.frame.queue);
        self.commit.set_layout_fired(screen, fired, last);
        let mut gate = std::mem::take(self.tree.report_gates.layout_gate_mut(screen));
        gate.active = true;
        gate.commit_gen = commit_gen;
        gate.nodes_gen = nodes_gen;
        gate.meta_nodes_gen = nodes_gen;
        gate.retained_splices = retained_splices;
        gate.same_topo_rebuilds = same_topo_rebuilds;
        gate.no_exiting = no_exiting;
        gate.live_layout_gen = live_layout_gen;
        gate.scale_bits = scale;
        gate.origin_bits = origin_bits;
        gate.zoom_bits = zoom_bits;
        gate.viewport_bits = viewport_bits;
        gate.quiet = quiet;
        gate.observer_count = observers.len();
        gate.observer_sig = observer_sig;
        Self::rebuild_layout_scrollports(&self.tree, &self.scroll.scrolls, observers, &mut gate);
        *self.tree.report_gates.layout_gate_mut(screen) = gate;
        queued
    }
}
