//! Global painter-order hit-testing merging base non-retained `HitState` lists (`hits`,
//! `wheel_hits`, `help_hits`, `drop_hits`, and `window_drag_hits`) with live independently
//! presented retained layers resolved from the exact `PresentedFrame` shown to the user at
//! `present_event_time_s()`, yielding to higher-z normal UI, popovers, portals, and modals.

use rune_motion::{NodeId, Vec2};
use rune_core::fx::FxHashMap;

use super::grid::{GridKind, RevCursor};
use super::presented_cursor::{HitRun, resolve_content_idx, resolve_root_idx, valid_run_entries};
use crate::present::{
    HitEntry, HitQuery, PresentBridge, PresentRect, PresentedFrame, RetainedLayerId,
    TargetGeneration, TargetRegistry,
};
use crate::runtime::{HashSet, RuntimeCore};

const INLINE_SEEN_CAP: usize = 8;
/// Stack-inline dedup buffer (`<= 8` distinct nodes), spilling to [`HashSet`] past 8.
struct InlineSeen { inline: [usize; INLINE_SEEN_CAP], len: usize, overflow: Option<HashSet<usize>> }
impl InlineSeen {
    #[inline] fn new() -> Self { Self { inline: [0; INLINE_SEEN_CAP], len: 0, overflow: None } }
    #[inline] fn insert(&mut self, value: usize) -> bool {
        if let Some(set) = self.overflow.as_mut() { return set.insert(value); }
        if self.inline[..self.len].contains(&value) { return false; }
        if self.len < INLINE_SEEN_CAP { self.inline[self.len] = value; self.len += 1; return true; }
        let mut set = HashSet::default();
        set.reserve(INLINE_SEEN_CAP * 2);
        set.extend(self.inline);
        let inserted = set.insert(value);
        self.overflow = Some(set);
        inserted
    }
}

/// Collects visible, unoccluded retained layers matching `slot_of` sorted descending by clamped
/// base slot for `O(B + L)` wheel/help merge walks.
#[inline(never)]
fn collect_layer_slots(
    bridge: &PresentBridge,
    frame: &PresentedFrame,
    reg: &crate::present::TargetRegistry,
    point: Vec2,
    base_len: usize,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    slot_of: &dyn Fn(&crate::present::RetainedLayerContent) -> Option<usize>,
) -> Vec<(usize, usize, PresentRect, Vec2, Vec2)> {
    let mut slots = Vec::new();
    for sample in frame.layers.iter().rev() {
        if !sample.is_visible() {
            continue;
        }
        let Some(clip) = sample
            .visible_bounds
            .and_then(|v| v.intersect(frame.viewport))
        else {
            continue;
        };
        let Some(ci) = resolve_content_idx(bridge, index_map, sample.id) else {
            continue;
        };
        let content = &bridge.contents[ci];
        let Some(raw_slot) = slot_of(content) else {
            continue;
        };
        if content.is_occluded_at(point) || reg.check_layer(sample.id, sample.generation).is_err() {
            continue;
        }
        let stat_origin = sample.screen_bounds.origin();
        let origin = Vec2::new(
            stat_origin.x - sample.snapped_scroll_offset.x,
            stat_origin.y - sample.snapped_scroll_offset.y,
        );
        slots.push((raw_slot.min(base_len), ci, clip, origin, stat_origin));
    }
    rune_core::sort::sort_by_u64_key_stable(&mut slots, |s| !(s.0 as u64));
    slots
}

/// Number of retained targets painted strictly before a base `help_hits` entry at `(help_idx, seq)`.
fn retained_targets_before_base_help(
    bridge: &PresentBridge,
    base_hits_len: usize,
    raw_seq: usize,
    help_idx: usize,
) -> usize {
    let mut sum = 0usize;
    for c in &bridge.contents {
        let slot = c.hit_slot.min(base_hits_len);
        if slot < raw_seq || (slot == raw_seq && c.help_slot <= help_idx) {
            sum = sum.saturating_add(c.targets.len());
        }
    }
    sum
}

/// Checks whether a `PresentedFrame::hit_order` entry belongs to a live `bridge.contents` layer
/// and passes `TargetRegistry` layer + target generation checks, caching layer checks across runs.
#[inline]
fn check_retained_entry(
    bridge: &PresentBridge,
    reg: &TargetRegistry,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    cur_layer: &mut Option<(RetainedLayerId, TargetGeneration, bool)>,
    entry: &HitEntry,
) -> bool {
    let layer_ok = match *cur_layer {
        Some((l, g, ok)) if l == entry.layer && g == entry.layer_generation => ok,
        _ => {
            let ok = resolve_content_idx(bridge, index_map, entry.layer).is_some()
                && reg.check_layer(entry.layer, entry.layer_generation).is_ok();
            *cur_layer = Some((entry.layer, entry.layer_generation, ok));
            ok
        }
    };
    layer_ok && reg.check_target(entry.target, entry.target_generation).is_ok()
}

fn has_retained_live_hit_in_frame(
    bridge: &PresentBridge,
    frame: &PresentedFrame,
    reg: &TargetRegistry,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    id: NodeId,
) -> bool {
    let mut cur_layer = None;
    frame
        .hit_order
        .iter()
        .any(|e| e.target.0 == id.0 && check_retained_entry(bridge, reg, index_map, &mut cur_layer, e))
}

impl RuntimeCore {
    /// Returns `true` when any live retained layer owns at least one `.help(...)` target so
    /// `help_changes()` does not short-circuit idle frames while hovering retained tooltips.
    #[inline]
    #[doc(hidden)] pub fn has_retained_help_hits(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(|b| b.contents.iter().any(|c| !c.help_targets.is_empty()))
    }

    /// Maps a base `drop_hits` entry at `(seq, drop_idx)` into the unified merged hit-index
    /// coordinate space used by `find_hit_with_presented` when retained layers are active,
    /// keeping drop-only overlays emitted after a retained layer (`c.drop_slot <= drop_idx`) above
    /// that layer's targets.
    #[inline]
    #[doc(hidden)] pub fn unified_drop_seq(&self, seq: usize, drop_idx: usize) -> usize {
        let Some(bridge) = self.paint.present.as_deref() else {
            return seq;
        };
        if !bridge.has_active_layers() {
            return seq;
        }
        let base_len = self.hit.hits.len();
        let mut before = 0usize;
        for c in &bridge.contents {
            let slot = c.hit_slot.min(base_len);
            if slot < seq || (slot == seq && c.drop_slot <= drop_idx) {
                before = before.saturating_add(c.targets.len());
            }
        }
        seq.saturating_add(before)
    }

    /// Active `PresentedFrame` `(delta, root_translation, outer_clip, root_idx)` in logical points
    /// for node `i` inside an eligible retained layer (single null check when unused).
    #[inline]
    fn presented_pose_for(&self, i: usize) -> Option<(Vec2, Vec2, [f32; 4], Option<usize>)> {
        let bridge = self.paint.present.as_deref()?;
        if !bridge.has_active_layers() || bridge.contents.is_empty() { return None; }
        let target_node = self.tree.get_node(i)?;
        let found = self.with_presented_contents_index(bridge, |_, root_map| {
            let mut cur = Some(i);
            while let Some(idx) = cur {
                if let Some(ci) = resolve_root_idx(bridge, root_map, self.tree.node(idx).id) { return Some((ci, idx)); }
                cur = self.tree.node(idx).parent();
            }
            None
        });
        let (content, root_idx) = match found {
            Some((ci, idx)) => (&bridge.contents[ci], Some(idx)),
            None => (bridge.content_for_node(target_node.id)?, None),
        };
        let (content_delta, root_translation, clip) = bridge.presented_content_pose(content, self.clock)?;
        let in_stationary = content.stationary_targets.count > 0 && {
            let mut c = Some(i);
            let mut found = false;
            while let Some(idx) = c {
                if content.stationary_targets.contains_node(self.tree.node(idx).id) {
                    found = true;
                    break;
                }
                if root_idx == Some(idx) {
                    break;
                }
                c = self.tree.node(idx).parent();
            }
            found
        };
        let delta = if in_stationary || (root_idx == Some(i) && (target_node.scroll.is_some() || content.painted_coverage.fixed_viewport_box)) { root_translation } else { content_delta };
        Some((delta, root_translation, clip, root_idx))
    }

    /// Shifts base node edges `[x0, y0, x1, y1]` by the active `PresentedFrame` offset when node
    /// `i` lives inside an eligible retained layer (single null check when unused).
    #[inline]
    #[doc(hidden)] pub fn offset_rect_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return self.spatial_offset_edges(i, r); };
        [r[0] + d.x, r[1] + d.y, r[2] + d.x, r[3] + d.y]
    }

    /// Shifts base node rect `[x, y, w, h]` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    #[doc(hidden)] pub fn offset_xywh_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return self.spatial_offset_xywh(i, r); };
        [r[0] + d.x, r[1] + d.y, r[2], r[3]]
    }

    /// Shifts base node origin `(x0, y0)` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    #[doc(hidden)] pub fn presented_origin_for(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return self.spatial_offset_point(i, x0, y0); };
        [x0 + d.x, y0 + d.y]
    }

    /// Adjusts logical-point clip `clip_pt` for node `i` inside an active retained layer: keeps
    /// the layer's live `outer` clip (and any root clip at `root_translation`, never shifted by
    /// scroll delta), shifting only clips introduced strictly below the layer root by `d`.
    #[inline]
    #[doc(hidden)] pub fn presented_clip_for(&self, i: usize, clip_pt: [f32; 4], include_self: bool) -> [f32; 4] {
        let Some((d, root_t, outer, root_idx)) = self.presented_pose_for(i) else { return self.spatial_clip_for_node(i, clip_pt, include_self); };
        if root_idx == Some(i) && !include_self { return outer; }
        let open = 9e5 / self.env.scale.max(1.0);
        let shift = |r: [f32; 4], o: Vec2| {
            let s = |v: f32, d: f32| if v.abs() >= open { v } else { v + d };
            [s(r[0], o.x), s(r[1], o.y), s(r[2], o.x), s(r[3], o.y)]
        };
        if root_idx == Some(i) { return crate::runtime::intersect(shift(clip_pt, root_t), outer); }
        let Some(root) = root_idx else { return crate::runtime::intersect(shift(clip_pt, d), outer); };
        let root_clip = self.paint.inh_scratch.get(root).map_or(crate::render::NO_CLIP, |h| self.paint.inh_clip_of(h)).map(|v| v / self.env.scale);
        let mut res = crate::runtime::intersect(shift(root_clip, root_t), outer);
        if root_clip.iter().all(|v| v.abs() >= open) { return crate::runtime::intersect(shift(clip_pt, d), res); }
        let mut cur = if include_self { Some(i) } else { self.tree.node(i).parent() };
        if cur == Some(root) { return res; }
        if clip_pt != root_clip {
            if clip_pt[0] > root_clip[0] && clip_pt[0].abs() < open { res[0] = res[0].max(clip_pt[0] + d.x); }
            if clip_pt[1] > root_clip[1] && clip_pt[1].abs() < open { res[1] = res[1].max(clip_pt[1] + d.y); }
            if clip_pt[2] < root_clip[2] && clip_pt[2].abs() < open { res[2] = res[2].min(clip_pt[2] + d.x); }
            if clip_pt[3] < root_clip[3] && clip_pt[3].abs() < open { res[3] = res[3].min(clip_pt[3] + d.y); }
        }
        while let Some(a) = cur {
            if a == root { break; }
            let n = self.tree.node(a);
            if (n.vis.clip.is_some() || n.scroll.is_some() || n.collapsing()) && let Some(&b) = self.paint.drawn.get(a) {
                let edges = [b[0], b[1], b[0] + b[2], b[1] + b[3]];
                let own = if n.vis.clip.is_some() || n.scroll.is_some() { n.child_clip_axes().intersect(crate::render::NO_CLIP, edges) } else { edges };
                res = crate::runtime::intersect(shift(own, d), res);
            }
            if self.paint.row_mask.get(a).copied().unwrap_or(-1.0) >= 0.0 && let Some(&b) = self.paint.drawn.get(a) {
                res[3] = res[3].min(b[1] + b[3] + d.y);
            }
            cur = n.parent();
        }
        res
    }

    /// Retains only node indices in `nodes` whose `NodeId` is a live hit target (present in base
    /// `hit.hits` or in an eligible retained layer's `PresentedFrame::hit_order`), preserving order
    /// without allocating temporary `Vec`s.
    #[doc(hidden)] pub fn retain_live_hit_nodes(&self, nodes: &mut Vec<usize>) {
        if nodes.is_empty() { return; }
        let bridge = self.paint.present.as_deref().is_some_and(crate::present::PresentBridge::has_active_layers).then_some(self.paint.present.as_deref()).flatten();
        let Some(bridge) = bridge else {
            nodes.retain(|&i| self.has_base_hit_id(self.tree.node(i).id));
            return;
        };
        if nodes.len() <= 64 {
            let (mut live, mut missing) = (0u64, 0u64);
            for (bit, &i) in nodes.iter().enumerate() {
                if self.has_base_hit_id(self.tree.node(i).id) { live |= 1u64 << bit; } else { missing |= 1u64 << bit; }
            }
            if missing == 0 { return; }
            let query = bridge.effective_hit_query(&HitQuery::hover(Vec2::ZERO, self.clock));
            if let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) {
                let reg = targets.as_ref();
                let mut cur_layer: Option<(RetainedLayerId, TargetGeneration, bool)> = None;
                self.with_presented_contents_index(bridge, |index_map, _| {
                    for entry in &frame.hit_order {
                        if missing == 0 { break; }
                        let entry_id = NodeId(entry.target.0);
                        let (mut matched, mut rem) = (0u64, missing);
                        while rem != 0 {
                            let bit = rem.trailing_zeros() as usize;
                            rem &= rem - 1;
                            if self.tree.node(nodes[bit]).id == entry_id { matched |= 1u64 << bit; }
                        }
                        if matched != 0 && check_retained_entry(bridge, reg, index_map, &mut cur_layer, entry) {
                            live |= matched;
                            missing &= !matched;
                        }
                    }
                });
            }
            let mut write = 0;
            for read in 0..nodes.len() {
                if (live & (1u64 << read)) != 0 {
                    nodes[write] = nodes[read];
                    write += 1;
                }
            }
            nodes.truncate(write);
            return;
        }
        if nodes.iter().all(|&i| self.has_base_hit_id(self.tree.node(i).id)) { return; }
        let query = bridge.effective_hit_query(&HitQuery::hover(Vec2::ZERO, self.clock));
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            nodes.retain(|&i| self.has_base_hit_id(self.tree.node(i).id));
            return;
        };
        let reg = targets.as_ref();
        nodes.retain(|&i| {
            let id = self.tree.node(i).id;
            self.has_base_hit_id(id) || self.with_presented_contents_index(bridge, |index_map, _| {
                has_retained_live_hit_in_frame(bridge, &frame, reg, index_map, id)
            })
        });
    }

    /// Streams merged `(idx, NodeId, rect)` hits in ascending then descending painter order for
    /// Windows `titlebar::window_drag_hits` without cloning a merged `Vec`, selecting the
    /// `PresentedFrame` once across both passes and reusing the cached retained run table.
    ///
    /// Note: holds a shared `self.hit.grids.borrow()` across visitor callbacks when retained
    /// layers are active, so callbacks must not mutably borrow `self.hit.grids`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn visit_window_drag_source_hits<S>(
        &self,
        mut state: S,
        mut scan_fwd: impl FnMut(&mut S, usize, NodeId, [f32; 4]),
        mut prepare_rev: impl FnMut(&mut S, usize) -> Option<usize>,
        mut scan_rev: impl FnMut(&mut S, usize, NodeId, [f32; 4]),
    ) -> S {
        let slice = self.hit.hits();
        let selected = self.paint.present.as_deref().is_some_and(crate::present::PresentBridge::has_active_layers)
            .then(|| self.paint.present.as_deref())
            .flatten()
            .and_then(|b| {
                b.select_frame_for_query(&b.effective_hit_query(&HitQuery::hover(Vec2::ZERO, self.clock)))
                    .ok()
                    .map(|sel| (b, sel))
            });
        let Some((bridge, (frame, _, targets))) = selected else {
            for (idx, &(id, r)) in slice.iter().enumerate() { scan_fwd(&mut state, idx, id, r); }
            let Some(min_idx) = prepare_rev(&mut state, slice.len()) else { return state };
            for (idx, &(id, r)) in slice.iter().enumerate().skip(min_idx).rev() { scan_rev(&mut state, idx, id, r); }
            return state;
        };
        let base_len = slice.len();
        self.ensure_presented_runs(bridge, &frame, base_len);
        let borrow = self.hit.grids.borrow();
        let runs = borrow.as_deref().map_or(&[][..], |g| g.presented_runs.runs.as_slice());
        let reg = targets.as_ref();
        let (mut total, mut ri) = (0usize, runs.len());
        for base_idx in 0..=base_len {
            while ri > 0 && runs[ri - 1].hit_slot == base_idx {
                ri -= 1;
                let Some(entries) = valid_run_entries(&frame, runs[ri], reg) else { continue };
                for entry in entries.iter().rev() {
                    if reg.check_target(entry.target, entry.target_generation).is_ok() {
                        scan_fwd(&mut state, total, NodeId(entry.target.0), entry.clipped_rect.edges());
                        total += 1;
                    }
                }
            }
            if let Some(&(id, r)) = slice.get(base_idx) {
                scan_fwd(&mut state, total, id, r);
                total += 1;
            }
        }
        let Some(min_idx) = prepare_rev(&mut state, total) else { return state };
        let (mut idx, mut ri) = (total, 0usize);
        for base_idx in (0..=base_len).rev() {
            while ri < runs.len() && runs[ri].hit_slot == base_idx {
                let run = runs[ri];
                ri += 1;
                let Some(entries) = valid_run_entries(&frame, run, reg) else { continue };
                for entry in entries {
                    if reg.check_target(entry.target, entry.target_generation).is_ok() {
                        idx -= 1;
                        if idx < min_idx { return state; }
                        scan_rev(&mut state, idx, NodeId(entry.target.0), entry.clipped_rect.edges());
                    }
                }
            }
            if base_idx > 0 {
                idx -= 1;
                if idx < min_idx { return state; }
                let (id, r) = slice[base_idx - 1];
                scan_rev(&mut state, idx, id, r);
            }
        }
        state
    }

    /// Zero-allocation point query at window points `(x, y)` answering whether Windows
    /// `WM_NCHITTEST` lands on an uncovered bare `.window_drag()` region (`HTCAPTION`), using
    /// `SpatialGrid` (with 1-ULP cell-boundary safety for non-power-of-two zoom) and the cached
    /// retained run table instead of cloning hit lists.
    #[cfg(target_os = "windows")]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn window_drag_hit_at(&self, x: f32, y: f32) -> crate::runtime::DragHitKind {
        use crate::runtime::DragHitKind;
        let exempt_only = self.has_window_modal();
        if exempt_only && !self.has_modal_exempt() { return DragHitKind::Client; }
        let zoom = self.zoom();
        if !(zoom > 0.0 && zoom.is_finite()) { return DragHitKind::Client; }
        let (vx, vy) = (x / zoom, y / zoom);
        let exact_zoom = zoom == 1.0 || (vx * zoom == x && vy * zoom == y);
        let safe_hit_grid = if self.paint.spatial.is_active() {
            exact_zoom
        } else if exact_zoom || !self.should_use_grid(self.hit.hits.len(), vx, vy) {
            true
        } else {
            self.ensure_grid(GridKind::Hits, &self.hit.hits, |&e| e);
            self.hit.grids.borrow().as_deref().is_some_and(|g| g.hits.cell_safe_for_ulp(vx, vy))
        };
        let mut hit_pred = |unified_k: usize, id: NodeId, r: [f32; 4]| {
            let &i = self.tree.node_index.get(&id)?;
            if self.subtree_exiting(i) || !self.allowed(i) { return None; }
            let rect = self.to_window(self.hit_screen_rect(id, r));
            (rect[2] > rect[0] && rect[3] > rect[1] && crate::overlay::options::contains(rect, x, y))
                .then_some((unified_k, i))
        };
        let top = if self.paint.present.as_deref().is_some_and(crate::present::PresentBridge::has_active_layers) {
            self.find_hit_with_presented_opt_grid(vx, vy, safe_hit_grid, &mut hit_pred)
        } else if safe_hit_grid {
            self.find_base_hit_index_at(vx, vy, &mut hit_pred)
        } else {
            self.hit.hits.iter().enumerate().rev().find_map(|(k, &(id, r))| hit_pred(k, id, r))
        };
        let Some((hit_k, hit_i)) = top else {
            return DragHitKind::Client;
        };
        if !self.win32_bare_drag_region(hit_i) || (exempt_only && !self.is_modal_exempt(hit_i)) { return DragHitKind::Client; }
        let hit = DragHitKind::Caption {
            double_click: self.tree.node(hit_i).window_drag() == crate::el::WindowDrag::Drag,
        };
        if !self.hit.has_help_hits() && !self.has_retained_help_hits() { return hit; }
        let mut help_pred = |hid: NodeId, hr: [f32; 4], link: Option<usize>| {
            let Some(&j) = self.tree.node_index.get(&hid) else { return false };
            if self.subtree_exiting(j) || !self.allowed(j) || self.win32_bare_drag_region(j) || self.help_text(j, link).is_none() {
                return false;
            }
            let rect = self.to_window(self.hit_screen_rect(hid, hr));
            rect[2] > rect[0] && rect[3] > rect[1] && crate::overlay::options::contains(rect, x, y)
        };
        let safe_help_grid = if self.paint.spatial.is_active() {
            exact_zoom
        } else if exact_zoom || !self.should_use_grid(self.hit.help_hits.len(), vx, vy) {
            true
        } else {
            self.ensure_grid(GridKind::Help, &self.hit.help_hits, |&(id, r, _, _)| (id, r));
            self.hit.grids.borrow().as_deref().is_some_and(|g| g.help.cell_safe_for_ulp(vx, vy))
        };
        let covered_by_help = if safe_help_grid || self.paint.present.as_deref().is_some_and(crate::present::PresentBridge::has_active_layers) {
            self.top_help_at(vx, vy, &mut help_pred).is_some_and(|(_, seq, _)| seq > hit_k)
        } else {
            self.hit.help_hits.iter().rev()
                .find(|&&(id, r, _, link)| help_pred(id, r, link))
                .is_some_and(|&(_, _, seq, _)| seq > hit_k)
        };
        if covered_by_help { DragHitKind::Client } else { hit }
    }

    /// Walks merged base `wheel_hits` and retained `wheel_targets` at `(x, y)` in reverse painter
    /// order using the selected `PresentedFrame`'s exact translated/clipped geometry in `O(B + W)`.
    #[doc(hidden)] pub fn find_wheel_hit_with_presented<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let slice = &self.hit.wheel_hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return slice.iter().rev().find_map(|&(id, r)| f(id, r));
        };
        let point = Vec2::new(x, y);
        let query = bridge.effective_hit_query(&HitQuery::hover(point, self.clock));
        let selected = bridge.select_frame_for_query(&query).ok();
        let layer_slots = selected.as_ref().map_or_else(Vec::new, |(frame, _, targets)| {
            self.with_presented_contents_index(bridge, |index_map, _| {
                collect_layer_slots(bridge, frame, targets.as_ref(), point, base_len, index_map, &|c: &crate::present::RetainedLayerContent| {
                    (!c.wheel_targets.is_empty()).then_some(c.wheel_slot)
                })
            })
        });
        let mut li = 0usize;

        for base_idx in (0..=base_len).rev() {
            while li < layer_slots.len() && layer_slots[li].0 == base_idx {
                let (_, ci, clip, origin, stat_origin) = layer_slots[li];
                li += 1;
                let content = &bridge.contents[ci];
                for (idx, &(nid, local)) in content.wheel_targets.iter().enumerate().rev() {
                    let o = if content.stationary_targets.contains_wheel(idx as u32) { stat_origin } else { origin };
                    let world = PresentRect::new(o.x + local.x, o.y + local.y, local.w, local.h);
                    if let Some(cr) = world.intersect(clip)
                        && cr.contains(point)
                        && let Some(out) = f(nid, cr.edges())
                    {
                        return Some(out);
                    }
                }
            }
            if base_idx > 0 {
                let (id, r) = slice[base_idx - 1];
                if let Some(out) = f(id, r) {
                    return Some(out);
                }
            }
        }
        None
    }

    /// Resolves topmost merged base `help_hits` and retained `help_targets` at `(x, y)` in reverse
    /// painter order using the selected `PresentedFrame`'s exact translated/clipped geometry and
    /// unified hit-index `seq` so intra-layer `.help(...)` children inside clickable retained
    /// parents are never falsely marked covered.
    #[doc(hidden)] pub fn top_help_with_presented(
        &self,
        x: f32,
        y: f32,
        mut contains: impl FnMut(NodeId, [f32; 4], Option<usize>) -> bool,
    ) -> Option<(NodeId, usize, Option<usize>)> {
        let slice = &self.hit.help_hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return slice
                .iter()
                .rev()
                .find(|&&(id, r, _, link)| contains(id, r, link))
                .map(|&(id, _, seq, link)| (id, seq, link));
        };
        let base_hits_len = self.hit.hits.len();
        let point = Vec2::new(x, y);
        let has_retained_help = bridge.contents.iter().any(|c| !c.help_targets.is_empty());
        let selected = has_retained_help
            .then(|| bridge.select_frame_for_query(&bridge.effective_hit_query(&HitQuery::hover(point, self.clock))).ok())
            .flatten();
        if let Some((ref frame, _, _)) = selected {
            self.ensure_presented_runs(bridge, frame, base_hits_len);
        }
        let layer_slots = selected.as_ref().map_or_else(Vec::new, |(frame, _, targets)| {
            self.with_presented_contents_index(bridge, |index_map, _| {
                collect_layer_slots(bridge, frame, targets.as_ref(), point, base_len, index_map, &|c: &crate::present::RetainedLayerContent| {
                    (!c.help_targets.is_empty()).then_some(c.help_slot)
                })
            })
        });
        let borrow = self.hit.grids.borrow();
        let prefix_targets: &[usize] = if selected.is_some() {
            borrow.as_deref().map_or(&[], |g| g.presented_runs.prefix_targets.as_slice())
        } else {
            &[]
        };
        let mut li = 0usize;

        for base_idx in (0..=base_len).rev() {
            while li < layer_slots.len() && layer_slots[li].0 == base_idx {
                let (_, ci, clip, origin, stat_origin) = layer_slots[li];
                li += 1;
                let content = &bridge.contents[ci];
                let prefix = prefix_targets.get(ci).copied().unwrap_or_else(|| {
                    bridge.contents[..ci].iter().map(|c| c.targets.len()).sum()
                });
                let layer_hit_base = content.hit_slot.min(base_hits_len) + prefix;
                for (idx, &(nid, local, local_seq, link)) in content.help_targets.iter().enumerate().rev() {
                    let o = if content.stationary_targets.contains_help(idx as u32) { stat_origin } else { origin };
                    let world = PresentRect::new(o.x + local.x, o.y + local.y, local.w, local.h);
                    if let Some(cr) = world.intersect(clip)
                        && cr.contains(point)
                        && contains(nid, cr.edges(), link)
                    {
                        return Some((nid, layer_hit_base + local_seq, link));
                    }
                }
            }
            if base_idx > 0 {
                let help_idx = base_idx - 1;
                let (id, r, raw_seq, link) = slice[help_idx];
                if contains(id, r, link) {
                    let unified_seq = raw_seq
                        + retained_targets_before_base_help(
                            bridge,
                            base_hits_len,
                            raw_seq,
                            help_idx,
                        );
                    return Some((id, unified_seq, link));
                }
            }
        }
        None
    }

    /// Merges interactive `hits`, retained `PresentedFrame::hit_order`, and `drop_hits` at `(x, y)`
    /// in exact reverse (front-to-back) global painter order using `SpatialGrid` for both base
    /// streams and the cached retained run table, preserving drop-only overlay z-order via
    /// `RetainedLayerContent::drop_slot`. Holds a shared `self.hit.grids.borrow()` across `resolve`.
    #[doc(hidden)] pub fn collect_hits_both_with_presented(
        &self, x: f32, y: f32, mut resolve: impl FnMut(NodeId) -> Option<usize>, out: &mut Vec<usize>,
    ) {
        let mut seen = InlineSeen::new();
        let mut push = |id: NodeId, r: [f32; 4]| {
            if self.hit_contains(id, r, x, y) && let Some(i) = resolve(id) && seen.insert(i) { out.push(i); }
        };
        let (hits, drops) = (&self.hit.hits, &self.hit.drop_hits);
        let (base_len, point) = (hits.len(), Vec2::new(x, y));
        let bridge = self.paint.present.as_deref();
        let selected = bridge.and_then(|b| b.select_frame_for_query(&b.effective_hit_query(&HitQuery::hover(point, self.clock))).ok());
        let (use_h, use_d) = (self.should_use_grid(base_len, x, y), self.should_use_grid(drops.len(), x, y));
        if use_h { self.ensure_grid(GridKind::Hits, hits, |&e| e); }
        if use_d { self.ensure_grid(GridKind::Drops, drops, |&(id, r, _)| (id, r)); }
        if let (Some(b), Some((frame, _, _))) = (bridge, selected.as_ref()) {
            self.ensure_presented_runs(b, frame, base_len);
        }
        let borrow = self.hit.grids.borrow();
        let runs: &[HitRun] = match (&selected, borrow.as_deref()) {
            (Some(_), Some(g)) => g.presented_runs.runs.as_slice(),
            _ => &[],
        };
        let mut hc = if use_h && let Some(s) = borrow.as_deref().and_then(|g| g.hits.query_slices(x, y)) {
            RevCursor::Grid(s)
        } else {
            RevCursor::Full(base_len)
        };
        let mut dc = if use_d && let Some(s) = borrow.as_deref().and_then(|g| g.drops.query_slices(x, y)) {
            RevCursor::Grid(s)
        } else {
            RevCursor::Full(drops.len())
        };
        let (mut next_h, mut next_d, mut ri) = (hc.next(), dc.next(), 0usize);

        loop {
            let key_h = next_h.map(|h| (h + 1, 0usize, 0u8));
            let key_r = runs.get(ri).map(|r| (r.hit_slot, bridge.map_or(0, |b| b.contents[r.content_idx].drop_slot), 1u8));
            let key_d = next_d.map(|d| (drops[d].2, d, 2u8));
            if key_h.is_none() && key_d.is_none() && key_r.is_none() { break; }
            if key_r >= key_d && key_r >= key_h {
                let run = runs[ri];
                ri += 1;
                if let (Some(b), Some((frame, _, targets))) = (bridge, &selected) {
                    if b.contents[run.content_idx].is_occluded_at(point) { continue; }
                    let reg = targets.as_ref();
                    let Some(entries) = valid_run_entries(frame, run, reg) else { continue };
                    for entry in entries {
                        if entry.clipped_rect.contains(point)
                            && reg.check_target(entry.target, entry.target_generation).is_ok()
                        {
                            push(NodeId(entry.target.0), entry.clipped_rect.edges());
                        }
                    }
                }
            } else if let Some(d) = next_d && key_d >= key_h {
                next_d = dc.next();
                let (id, r, _) = drops[d];
                push(id, r);
            } else if let Some(h) = next_h {
                next_h = hc.next();
                let (id, r) = hits[h];
                push(id, r);
            }
        }
    }

    /// Checks whether a retained layer target `id` is currently hit at `(x, y)` in the presented
    /// frame (returning `Some(true)` if hit and unoccluded, `Some(false)` if owned by a live
    /// retained layer but missed/occluded, or `None` if `id` is not a retained target).
    #[doc(hidden)] pub fn has_retained_node_hit_at(&self, id: NodeId, x: f32, y: f32) -> Option<bool> {
        let bridge = self.paint.present.as_deref()?;
        let content = bridge.contents.iter().find(|c| c.targets.iter().any(|t| t.node_id == id))?;
        let point = Vec2::new(x, y);
        if content.is_occluded_at(point) { return Some(false); }
        let query = bridge.effective_hit_query(&HitQuery::release(point, self.clock));
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else { return Some(false); };
        let reg = targets.as_ref();
        Some(frame.hit_order.iter().any(|e| {
            e.target.0 == id.0 && e.layer == content.layer_id && e.clipped_rect.contains(point)
                && reg.check_layer(e.layer, e.layer_generation).is_ok()
                && reg.check_target(e.target, e.target_generation).is_ok()
        }))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn test_probe_presented_hits(
        &self,
        x: f32,
        y: f32,
    ) -> (Option<NodeId>, Option<NodeId>, Vec<usize>) {
        let wheel = self.find_wheel_hit_at(x, y, |id, r| {
            self.hit_contains(id, r, x, y).then_some(id)
        });
        let help = self
            .top_help_at(x, y, |id, r, _| self.hit_contains(id, r, x, y))
            .map(|(id, _, _)| id);
        let mut both = Vec::new();
        self.collect_hits_at(
            x,
            y,
            true,
            true,
            |id| self.tree.node_index.get(&id).copied(),
            &mut both,
        );
        (wheel, help, both)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn test_probe_help_state(&self) -> (bool, bool, bool, bool) {
        (
            self.hit.has_help_hits(),
            self.has_retained_help_hits(),
            self.help_changes(),
            self.help_tooltip().is_some(),
        )
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn for_each_live_hit_id_oracle(&self, mut f: impl FnMut(NodeId)) {
        let slice = &self.hit.hits;
        if !self.paint.present.as_deref().is_some_and(crate::present::PresentBridge::has_active_layers) {
            for &(id, _) in slice { f(id); }
            return;
        }
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else { return; };
        let query = bridge.effective_hit_query(&HitQuery::hover(Vec2::ZERO, self.clock));
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            for &(id, _) in slice { f(id); }
            return;
        };
        let reg = targets.as_ref();
        self.ensure_presented_runs(bridge, &frame, base_len);
        let borrow = self.hit.grids.borrow();
        let runs = borrow.as_deref().map_or(&[][..], |g| g.presented_runs.runs.as_slice());
        let mut ri = runs.len();
        for base_idx in 0..=base_len {
            while ri > 0 && runs[ri - 1].hit_slot == base_idx {
                ri -= 1;
                let Some(entries) = valid_run_entries(&frame, runs[ri], reg) else { continue };
                for entry in entries.iter().rev() {
                    if reg.check_target(entry.target, entry.target_generation).is_ok() {
                        f(NodeId(entry.target.0));
                    }
                }
            }
            if let Some(&(id, _)) = slice.get(base_idx) { f(id); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{INLINE_SEEN_CAP, InlineSeen};

    #[test]
    fn inline_seen_dedups_inline_then_spills_past_cap() {
        let mut seen = InlineSeen::new();
        assert!(seen.insert(0));
        assert!(!seen.insert(0));
        for i in 1..INLINE_SEEN_CAP {
            assert!(seen.insert(i));
        }
        assert!(seen.overflow.is_none());
        for i in 0..INLINE_SEEN_CAP {
            assert!(!seen.insert(i));
        }
        assert!(seen.overflow.is_none());
        assert!(seen.insert(INLINE_SEEN_CAP));
        assert!(seen.overflow.is_some());
        assert!(!seen.insert(0));
        assert!(!seen.insert(INLINE_SEEN_CAP));
        assert!(seen.insert(INLINE_SEEN_CAP + 42));
    }

    #[test]
    fn inline_seen_does_not_leak_zero_on_spill() {
        let mut seen = InlineSeen::new();
        for i in 1..=INLINE_SEEN_CAP {
            assert!(seen.insert(i * 10));
        }
        assert!(seen.overflow.is_none());
        assert!(seen.insert(0));
        assert!(seen.overflow.is_some());
        assert!(!seen.insert(0));
        assert!(!seen.insert(10));
    }
}
