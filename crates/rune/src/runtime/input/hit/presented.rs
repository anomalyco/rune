//! Global painter-order hit-testing merging base non-retained `HitState` lists (`hits`,
//! `wheel_hits`, `help_hits`, `drop_hits`, and `window_drag_hits`) with live independently
//! presented retained layers resolved from the exact `PresentedFrame` shown to the user at
//! `present_event_time_s()`, yielding to higher-z normal UI, popovers, portals, and modals.

#[cfg(target_os = "windows")]
use std::borrow::Cow;
use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};
use rustc_hash::FxHashMap;

use crate::present::{
    HitEntry, HitQuery, PresentBridge, PresentRect, PresentedFrame, RetainedLayerId,
    TargetGeneration, TargetRegistry,
};
use crate::runtime::{HashSet, RuntimeCore};

/// Contiguous slice of `PresentedFrame::hit_order` belonging to one live retained layer.
#[derive(Clone, Copy)]
struct HitRun {
    content_idx: usize,
    hit_slot: usize,
    prefix_targets: usize,
    start: usize,
    end: usize,
}

/// Computes cumulative target counts across `bridge.contents` (`prefix[i] = sum_{j < i} len_j`)
/// plus the total retained target count, in `O(L)` time.
fn content_target_prefixes(bridge: &PresentBridge) -> (Vec<usize>, usize) {
    let mut prefix = Vec::with_capacity(bridge.contents.len());
    let mut total = 0usize;
    for c in &bridge.contents {
        prefix.push(total);
        total = total.saturating_add(c.targets.len());
    }
    (prefix, total)
}

/// Looks up `layer` inside `bridge.contents` in `O(1)` when `index_map` is populated (`L > 16`)
/// or via a tiny linear scan when `L <= 16`.
#[inline]
fn resolve_content_idx(
    bridge: &PresentBridge,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    layer: RetainedLayerId,
) -> Option<usize> {
    if let Some(map) = index_map {
        map.get(&layer).copied()
    } else {
        bridge.contents.iter().position(|c| c.layer_id == layer)
    }
}

/// Groups contiguous per-layer runs in `frame.hit_order` sorted descending by clamped `hit_slot`
/// (preserving front-to-back `hit_order` precedence within equal slots), enabling `O(B + H)` merge
/// walks across base `hits` and retained `hit_order`.
fn build_hit_runs(
    bridge: &PresentBridge,
    frame: &PresentedFrame,
    base_len: usize,
) -> (Vec<HitRun>, usize) {
    let (prefix, total_targets) = content_target_prefixes(bridge);
    let index_map = (bridge.contents.len() > 16).then(|| {
        bridge
            .contents
            .iter()
            .enumerate()
            .map(|(idx, c)| (c.layer_id, idx))
            .collect::<FxHashMap<_, _>>()
    });
    let mut runs = Vec::with_capacity(bridge.contents.len());
    let entries = &frame.hit_order;
    let mut i = 0usize;
    let mut needs_sort = false;
    let mut prev_slot = usize::MAX;
    while i < entries.len() {
        let layer = entries[i].layer;
        let start = i;
        i += 1;
        while i < entries.len() && entries[i].layer == layer {
            i += 1;
        }
        let Some(content_idx) = resolve_content_idx(bridge, index_map.as_ref(), layer) else {
            continue;
        };
        let hit_slot = bridge.contents[content_idx].hit_slot.min(base_len);
        if hit_slot > prev_slot {
            needs_sort = true;
        }
        prev_slot = hit_slot;
        runs.push(HitRun {
            content_idx,
            hit_slot,
            prefix_targets: prefix[content_idx],
            start,
            end: i,
        });
    }
    if needs_sort {
        runs.sort_by_key(|r| std::cmp::Reverse(r.hit_slot));
    }
    (runs, total_targets)
}

/// Collects visible, unoccluded retained layers matching `slot_of` sorted descending by clamped
/// base slot for `O(B + L)` wheel/help merge walks.
fn collect_layer_slots(
    bridge: &PresentBridge,
    frame: &PresentedFrame,
    reg: &crate::present::TargetRegistry,
    point: Vec2,
    base_len: usize,
    slot_of: impl Fn(&crate::present::RetainedLayerContent) -> Option<usize>,
) -> Vec<(usize, usize, PresentRect, Vec2)> {
    let index_map = (bridge.contents.len() > 16).then(|| {
        bridge
            .contents
            .iter()
            .enumerate()
            .map(|(idx, c)| (c.layer_id, idx))
            .collect::<FxHashMap<_, _>>()
    });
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
        let Some(ci) = resolve_content_idx(bridge, index_map.as_ref(), sample.id) else {
            continue;
        };
        let content = &bridge.contents[ci];
        let Some(raw_slot) = slot_of(content) else {
            continue;
        };
        if content.is_occluded_at(point) || reg.check_layer(sample.id, sample.generation).is_err() {
            continue;
        }
        let origin = Vec2::new(
            sample.screen_bounds.x - sample.snapped_scroll_offset.x,
            sample.screen_bounds.y - sample.snapped_scroll_offset.y,
        );
        slots.push((raw_slot.min(base_len), ci, clip, origin));
    }
    slots.sort_by_key(|s| std::cmp::Reverse(s.0));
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
    cur_layer: &mut Option<(RetainedLayerId, TargetGeneration, bool)>,
    entry: &HitEntry,
) -> bool {
    let layer_ok = match *cur_layer {
        Some((l, g, ok)) if l == entry.layer && g == entry.layer_generation => ok,
        _ => {
            let ok = bridge.contents.iter().any(|c| c.layer_id == entry.layer)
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
    id: NodeId,
) -> bool {
    let mut cur_layer = None;
    frame
        .hit_order
        .iter()
        .any(|e| e.target.0 == id.0 && check_retained_entry(bridge, reg, &mut cur_layer, e))
}

impl RuntimeCore {
    /// Returns `true` when any live retained layer owns at least one `.help(...)` target so
    /// `help_changes()` does not short-circuit idle frames while hovering retained tooltips.
    #[inline]
    pub(in crate::runtime::input) fn has_retained_help_hits(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(|b| b.contents.iter().any(|c| !c.help_targets.is_empty()))
    }

    /// Maps a base `drop_hits` sequence number into the unified merged hit-index coordinate space
    /// used by `find_hit_with_presented` when retained layers are active.
    #[inline]
    pub(in crate::runtime::input::hit) fn unified_drop_seq(&self, seq: usize) -> usize {
        let Some(bridge) = self.paint.present.as_deref() else {
            return seq;
        };
        if !bridge.has_active_layers() {
            return seq;
        }
        let base_len = self.hit.hits.len();
        let mut before = 0usize;
        for c in &bridge.contents {
            if c.hit_slot.min(base_len) < seq {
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
        if !bridge.has_active_layers() { return None; }
        let target_node = self.tree.nodes.get(i)?;
        let mut cur = Some(i);
        let (content, root_idx) = loop {
            let Some(idx) = cur else { break (bridge.content_for_node(target_node.id)?, None); };
            let id = self.tree.nodes[idx].id;
            if let Some(c) = bridge.contents.iter().find(|c| c.root_node == id) { break (c, Some(idx)); }
            cur = self.tree.nodes[idx].parent();
        };
        let (content_delta, root_translation, clip) = bridge.presented_content_pose(content, self.present_event_time_s())?;
        let delta = if root_idx == Some(i) && (target_node.scroll.is_some() || content.painted_coverage.fixed_viewport_box) { root_translation } else { content_delta };
        Some((delta, root_translation, clip, root_idx))
    }

    /// Shifts base node edges `[x0, y0, x1, y1]` by the active `PresentedFrame` offset when node
    /// `i` lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn offset_rect_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return r; };
        [r[0] + d.x, r[1] + d.y, r[2] + d.x, r[3] + d.y]
    }

    /// Shifts base node rect `[x, y, w, h]` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn offset_xywh_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return r; };
        [r[0] + d.x, r[1] + d.y, r[2], r[3]]
    }

    /// Shifts base node origin `(x0, y0)` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn presented_origin_for(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        let Some((d, _, _, _)) = self.presented_pose_for(i) else { return [x0, y0]; };
        [x0 + d.x, y0 + d.y]
    }

    /// Adjusts logical-point clip `clip_pt` for node `i` inside an active retained layer: keeps
    /// the layer's live `outer` clip (and any root clip at `root_translation`, never shifted by
    /// scroll delta), shifting only clips introduced strictly below the layer root by `d`.
    #[inline]
    pub(in crate::runtime) fn presented_clip_for(&self, i: usize, clip_pt: [f32; 4], include_self: bool) -> [f32; 4] {
        let Some((d, root_t, outer, root_idx)) = self.presented_pose_for(i) else { return clip_pt; };
        if root_idx == Some(i) && !include_self { return outer; }
        let open = 9e5 / self.env.scale.max(1.0);
        let shift = |r: [f32; 4], o: Vec2| {
            let s = |v: f32, d: f32| if v.abs() >= open { v } else { v + d };
            [s(r[0], o.x), s(r[1], o.y), s(r[2], o.x), s(r[3], o.y)]
        };
        if root_idx == Some(i) { return crate::runtime::intersect(shift(clip_pt, root_t), outer); }
        let Some(root) = root_idx else { return crate::runtime::intersect(shift(clip_pt, d), outer); };
        let root_clip = self.paint.inh_scratch.get(root).map_or(crate::render::NO_CLIP, |h| h.clip).map(|v| v / self.env.scale);
        let mut res = crate::runtime::intersect(shift(root_clip, root_t), outer);
        if root_clip.iter().all(|v| v.abs() >= open) { return crate::runtime::intersect(shift(clip_pt, d), res); }
        let mut cur = if include_self { Some(i) } else { self.tree.nodes[i].parent() };
        if cur == Some(root) { return res; }
        if clip_pt != root_clip {
            if clip_pt[0] > root_clip[0] && clip_pt[0].abs() < open { res[0] = res[0].max(clip_pt[0] + d.x); }
            if clip_pt[1] > root_clip[1] && clip_pt[1].abs() < open { res[1] = res[1].max(clip_pt[1] + d.y); }
            if clip_pt[2] < root_clip[2] && clip_pt[2].abs() < open { res[2] = res[2].min(clip_pt[2] + d.x); }
            if clip_pt[3] < root_clip[3] && clip_pt[3].abs() < open { res[3] = res[3].min(clip_pt[3] + d.y); }
        }
        while let Some(a) = cur {
            if a == root { break; }
            let n = &self.tree.nodes[a];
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
    pub(in crate::runtime::input) fn retain_live_hit_nodes(&self, nodes: &mut Vec<usize>) {
        if nodes.is_empty() { return; }
        let bridge = self.paint.has_active_retained_layers().then_some(self.paint.present.as_deref()).flatten();
        let Some(bridge) = bridge else {
            nodes.retain(|&i| self.has_base_hit_id(self.tree.nodes[i].id));
            return;
        };
        if nodes.len() <= 64 {
            let (mut live, mut missing) = (0u64, 0u64);
            for (bit, &i) in nodes.iter().enumerate() {
                if self.has_base_hit_id(self.tree.nodes[i].id) { live |= 1u64 << bit; } else { missing |= 1u64 << bit; }
            }
            if missing == 0 { return; }
            let query = HitQuery::hover(Vec2::ZERO, self.present_event_time_s());
            if let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) {
                let reg = targets.as_ref();
                let mut cur_layer: Option<(RetainedLayerId, TargetGeneration, bool)> = None;
                for entry in &frame.hit_order {
                    if missing == 0 { break; }
                    let entry_id = NodeId(entry.target.0);
                    let (mut matched, mut rem) = (0u64, missing);
                    while rem != 0 {
                        let bit = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        if self.tree.nodes[nodes[bit]].id == entry_id { matched |= 1u64 << bit; }
                    }
                    if matched != 0 && check_retained_entry(bridge, reg, &mut cur_layer, entry) {
                        live |= matched;
                        missing &= !matched;
                    }
                }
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
        if nodes.iter().all(|&i| self.has_base_hit_id(self.tree.nodes[i].id)) { return; }
        let query = HitQuery::hover(Vec2::ZERO, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            nodes.retain(|&i| self.has_base_hit_id(self.tree.nodes[i].id));
            return;
        };
        let reg = targets.as_ref();
        nodes.retain(|&i| {
            let id = self.tree.nodes[i].id;
            self.has_base_hit_id(id) || has_retained_live_hit_in_frame(bridge, &frame, reg, id)
        });
    }

    /// Returns merged `(NodeId, rect)` hits in ascending painter order for Windows
    /// `titlebar::window_drag_hits` (`Cow::Borrowed` with zero allocation when no retained layers
    /// are active), in `O(B + H)` time, keeping retained controls above a titlebar drag region in
    /// `HTCLIENT`.
    #[cfg(target_os = "windows")]
    pub(in crate::runtime::input) fn window_drag_source_hits(
        &self,
    ) -> Cow<'_, [(NodeId, [f32; 4])]> {
        let slice = self.hit.hits();
        if !self.paint.has_active_retained_layers() {
            return Cow::Borrowed(slice);
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return Cow::Borrowed(slice);
        };
        let query = HitQuery::hover(Vec2::ZERO, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            return Cow::Borrowed(slice);
        };
        let reg = targets.as_ref();
        let base_len = slice.len();
        let (runs, _) = build_hit_runs(bridge, &frame, base_len);
        let mut merged = Vec::with_capacity(base_len + frame.hit_order.len());
        let mut ri = runs.len();
        for base_idx in 0..=base_len {
            while ri > 0 && runs[ri - 1].hit_slot == base_idx {
                ri -= 1;
                let run = runs[ri];
                let entries = &frame.hit_order[run.start..run.end];
                if let Some(first) = entries.first()
                    && reg
                        .check_layer(first.layer, first.layer_generation)
                        .is_err()
                {
                    continue;
                }
                for entry in entries.iter().rev() {
                    if reg
                        .check_target(entry.target, entry.target_generation)
                        .is_ok()
                    {
                        merged.push((NodeId(entry.target.0), entry.clipped_rect.edges()));
                    }
                }
            }
            if let Some(&entry) = slice.get(base_idx) {
                merged.push(entry);
            }
        }
        Cow::Owned(merged)
    }

    /// Walks merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)` in
    /// exact reverse (front-to-back) global painter z-order in `O(B + H)` time, honoring
    /// fail-closed `overlay_occluders`, validating live target/layer generations, and passing each
    /// entry's exact unified global hit index to `f`.
    pub(in crate::runtime::input::hit) fn find_hit_with_presented<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return slice.iter().enumerate().rev().find_map(|(k, &(id, r))| f(k, id, r));
        };
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();
        let (runs, total_targets) = match selected.as_ref() {
            Some((frame, _, _)) => build_hit_runs(bridge, frame, base_len),
            None => (Vec::new(), content_target_prefixes(bridge).1),
        };
        let mut ri = 0usize;
        let mut c_end = bridge.contents.len();
        let mut rem_targets = total_targets;

        for base_idx in (0..=base_len).rev() {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                while ri < runs.len() && runs[ri].hit_slot == base_idx {
                    let run = runs[ri];
                    ri += 1;
                    let content = &bridge.contents[run.content_idx];
                    if content.is_occluded_at(point) {
                        continue;
                    }
                    let entries = &frame.hit_order[run.start..run.end];
                    if entries.first().is_some_and(|e| reg.check_layer(e.layer, e.layer_generation).is_err()) {
                        continue;
                    }
                    let mut local_cursor = content.targets.len();
                    for entry in entries {
                        let local_idx = content.targets[..local_cursor]
                            .iter()
                            .rposition(|t| t.target == entry.target)
                            .map_or(0, |idx| { local_cursor = idx; idx });
                        if !entry.clipped_rect.contains(point)
                            || reg.check_target(entry.target, entry.target_generation).is_err()
                        {
                            continue;
                        }
                        let unified_k = run.hit_slot + run.prefix_targets + local_idx;
                        if let Some(out) = f(unified_k, NodeId(entry.target.0), entry.clipped_rect.edges()) {
                            return Some(out);
                        }
                    }
                }
            }
            if base_idx > 0 {
                let k = base_idx - 1;
                while c_end > 0 && bridge.contents[c_end - 1].hit_slot.min(base_len) > k {
                    c_end -= 1;
                    rem_targets = rem_targets.saturating_sub(bridge.contents[c_end].targets.len());
                }
                let (id, r) = slice[k];
                if let Some(out) = f(k + rem_targets, id, r) {
                    return Some(out);
                }
            }
        }
        None
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in exact reverse (front-to-back) global painter z-order until `Break`.
    pub(in crate::runtime::input::hit) fn for_each_hit_rev_with_presented(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>,
    ) {
        let _ = self.find_hit_with_presented(x, y, |_, id, r| match f(id, r) {
            ControlFlow::Continue(()) => None,
            ControlFlow::Break(()) => Some(()),
        });
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in ascending (back-to-front) global painter z-order in `O(B + H)` time.
    pub(in crate::runtime::input::hit) fn for_each_hit_with_presented(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            for &(id, r) in slice {
                f(id, r);
            }
            return;
        };
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            for &(id, r) in slice {
                f(id, r);
            }
            return;
        };
        let reg = targets.as_ref();
        let (runs, _) = build_hit_runs(bridge, &frame, base_len);
        let mut ri = runs.len();

        for base_idx in 0..=base_len {
            while ri > 0 && runs[ri - 1].hit_slot == base_idx {
                ri -= 1;
                let run = runs[ri];
                let content = &bridge.contents[run.content_idx];
                if content.is_occluded_at(point) {
                    continue;
                }
                let entries = &frame.hit_order[run.start..run.end];
                if let Some(first) = entries.first()
                    && reg
                        .check_layer(first.layer, first.layer_generation)
                        .is_err()
                {
                    continue;
                }
                for entry in entries.iter().rev() {
                    if !entry.clipped_rect.contains(point)
                        || reg
                            .check_target(entry.target, entry.target_generation)
                            .is_err()
                    {
                        continue;
                    }
                    f(NodeId(entry.target.0), entry.clipped_rect.edges());
                }
            }
            if let Some(&(id, r)) = slice.get(base_idx) {
                f(id, r);
            }
        }
    }

    /// Walks merged base `wheel_hits` and retained `wheel_targets` at `(x, y)` in reverse painter
    /// order using the selected `PresentedFrame`'s exact translated/clipped geometry in `O(B + W)`.
    pub(in crate::runtime::input::hit) fn find_wheel_hit_with_presented<T>(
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
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();
        let layer_slots = selected
            .as_ref()
            .map_or_else(Vec::new, |(frame, _, targets)| {
                collect_layer_slots(bridge, frame, targets.as_ref(), point, base_len, |c| {
                    (!c.wheel_targets.is_empty()).then_some(c.wheel_slot)
                })
            });
        let mut li = 0usize;

        for base_idx in (0..=base_len).rev() {
            while li < layer_slots.len() && layer_slots[li].0 == base_idx {
                let (_, ci, clip, origin) = layer_slots[li];
                li += 1;
                for &(nid, local) in bridge.contents[ci].wheel_targets.iter().rev() {
                    let world =
                        PresentRect::new(origin.x + local.x, origin.y + local.y, local.w, local.h);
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
    pub(in crate::runtime::input::hit) fn top_help_with_presented(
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
        let (prefix_targets, _) = content_target_prefixes(bridge);
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();
        let layer_slots = selected
            .as_ref()
            .map_or_else(Vec::new, |(frame, _, targets)| {
                collect_layer_slots(bridge, frame, targets.as_ref(), point, base_len, |c| {
                    (!c.help_targets.is_empty()).then_some(c.help_slot)
                })
            });
        let mut li = 0usize;

        for base_idx in (0..=base_len).rev() {
            while li < layer_slots.len() && layer_slots[li].0 == base_idx {
                let (_, ci, clip, origin) = layer_slots[li];
                li += 1;
                let content = &bridge.contents[ci];
                let layer_hit_base = content.hit_slot.min(base_hits_len) + prefix_targets[ci];
                for &(nid, local, local_seq, link) in content.help_targets.iter().rev() {
                    let world =
                        PresentRect::new(origin.x + local.x, origin.y + local.y, local.w, local.h);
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
    /// in exact reverse (front-to-back) global painter order in `O(B + D + H)` time for
    /// `collect_hits_at(true, true)`.
    pub(in crate::runtime::input::hit) fn collect_hits_both_with_presented(
        &self, x: f32, y: f32, mut resolve: impl FnMut(NodeId) -> Option<usize>, out: &mut Vec<usize>,
    ) {
        let mut seen = HashSet::default();
        let mut push = |id: NodeId, r: [f32; 4]| {
            if self.hit_contains(id, r, x, y) && let Some(i) = resolve(id) && seen.insert(i) { out.push(i); }
        };
        let (hits, drops) = (&self.hit.hits, &self.hit.drop_hits);
        let (base_len, mut di, point) = (hits.len(), drops.len(), Vec2::new(x, y));
        let bridge = self.paint.present.as_deref();
        let selected = bridge.and_then(|b| b.select_frame_for_query(&HitQuery::hover(point, self.present_event_time_s())).ok());
        let runs = match (bridge, selected.as_ref()) {
            (Some(b), Some((frame, _, _))) => build_hit_runs(b, frame, base_len).0,
            _ => Vec::new(),
        };
        let mut ri = 0usize;

        for base_idx in (0..=base_len).rev() {
            // Any drop targets emitted at `seq > base_idx` sit above `hits[..base_idx]` and above
            // retained layers spliced at `base_idx`.
            while di > 0 && drops[di - 1].2 > base_idx {
                di -= 1;
                let (id, r, _) = drops[di];
                push(id, r);
            }
            if let (Some(bridge), Some((frame, _, targets))) = (bridge, &selected) {
                let reg = targets.as_ref();
                while ri < runs.len() && runs[ri].hit_slot == base_idx {
                    let run = runs[ri];
                    ri += 1;
                    if bridge.contents[run.content_idx].is_occluded_at(point) { continue; }
                    let entries = &frame.hit_order[run.start..run.end];
                    if entries.first().is_some_and(|e| reg.check_layer(e.layer, e.layer_generation).is_err()) { continue; }
                    for entry in entries {
                        if entry.clipped_rect.contains(point)
                            && reg.check_target(entry.target, entry.target_generation).is_ok()
                        {
                            push(NodeId(entry.target.0), entry.clipped_rect.edges());
                        }
                    }
                }
            }
            while di > 0 && drops[di - 1].2 == base_idx {
                di -= 1;
                let (id, r, _) = drops[di];
                push(id, r);
            }
            if base_idx > 0 {
                let (id, r) = hits[base_idx - 1];
                push(id, r);
            }
        }
        while di > 0 {
            di -= 1;
            let (id, r, _) = drops[di];
            push(id, r);
        }
    }

    /// Checks whether a retained layer target `id` is currently hit at `(x, y)` in the presented
    /// frame (returning `Some(true)` if hit and unoccluded, `Some(false)` if owned by a live
    /// retained layer but missed/occluded, or `None` if `id` is not a retained target).
    pub(in crate::runtime::input::hit) fn has_retained_node_hit_at(&self, id: NodeId, x: f32, y: f32) -> Option<bool> {
        let bridge = self.paint.present.as_deref()?;
        let content = bridge.contents.iter().find(|c| c.targets.iter().any(|t| t.node_id == id))?;
        let point = Vec2::new(x, y);
        if content.is_occluded_at(point) { return Some(false); }
        let query = HitQuery::release(point, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else { return Some(false); };
        let reg = targets.as_ref();
        Some(frame.hit_order.iter().any(|e| {
            e.target.0 == id.0 && e.layer == content.layer_id && e.clipped_rect.contains(point)
                && reg.check_layer(e.layer, e.layer_generation).is_ok()
                && reg.check_target(e.target, e.target_generation).is_ok()
        }))
    }

    #[cfg(test)]
    pub(crate) fn test_probe_presented_hits(
        &self,
        x: f32,
        y: f32,
    ) -> (Option<NodeId>, Option<NodeId>, Vec<usize>) {
        let wheel = self.find_wheel_hit_at(x, y, |id, r| {
            crate::overlay::options::contains(r, x, y).then_some(id)
        });
        let help = self
            .top_help_at(x, y, |_, r, _| crate::overlay::options::contains(r, x, y))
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

    #[cfg(test)]
    pub(crate) fn test_probe_help_state(&self) -> (bool, bool, bool, bool) {
        (
            self.hit.has_help_hits(),
            self.has_retained_help_hits(),
            self.help_changes(),
            self.help_tooltip().is_some(),
        )
    }

    #[cfg(test)]
    pub(in crate::runtime::input) fn for_each_live_hit_id_oracle(&self, mut f: impl FnMut(NodeId)) {
        let slice = &self.hit.hits;
        if !self.paint.has_active_retained_layers() {
            for &(id, _) in slice { f(id); }
            return;
        }
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else { return; };
        let query = HitQuery::hover(Vec2::ZERO, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            for &(id, _) in slice { f(id); }
            return;
        };
        let reg = targets.as_ref();
        let (runs, _) = build_hit_runs(bridge, &frame, base_len);
        let mut ri = runs.len();
        for base_idx in 0..=base_len {
            while ri > 0 && runs[ri - 1].hit_slot == base_idx {
                ri -= 1;
                let run = runs[ri];
                let entries = &frame.hit_order[run.start..run.end];
                if let Some(first) = entries.first()
                    && reg.check_layer(first.layer, first.layer_generation).is_err()
                {
                    continue;
                }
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
