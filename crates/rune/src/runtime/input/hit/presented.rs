//! Global painter-order hit-testing merging base non-retained `HitState` lists (`hits`,
//! `wheel_hits`, `help_hits`, `drop_hits`, and `window_drag_hits`) with live independently
//! presented retained layers resolved from the exact `PresentedFrame` shown to the user at
//! `present_event_time_s()`, yielding to higher-z normal UI, popovers, portals, and modals.

#[cfg(target_os = "windows")]
use std::borrow::Cow;
use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};

use crate::present::{HitQuery, PresentRect};
use crate::runtime::{HashSet, RuntimeCore};

impl RuntimeCore {
    /// Shifts base node edges `[x0, y0, x1, y1]` by the active `PresentedFrame` offset when node
    /// `i` lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn offset_rect_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some(bridge) = self.paint.present.as_deref() else {
            return r;
        };
        if !bridge.has_active_layers() {
            return r;
        }
        let Some(delta) =
            bridge.presented_node_offset(self.tree.nodes[i].id, self.present_event_time_s())
        else {
            return r;
        };
        [
            r[0] + delta.x,
            r[1] + delta.y,
            r[2] + delta.x,
            r[3] + delta.y,
        ]
    }

    /// Shifts base node origin `(x0, y0)` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn presented_origin_for(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        let Some(bridge) = self.paint.present.as_deref() else {
            return [x0, y0];
        };
        if !bridge.has_active_layers() {
            return [x0, y0];
        }
        let Some(delta) =
            bridge.presented_node_offset(self.tree.nodes[i].id, self.present_event_time_s())
        else {
            return [x0, y0];
        };
        [x0 + delta.x, y0 + delta.y]
    }

    /// Returns `true` if any live hit `NodeId` (base `hits` or retained `PresentedFrame::hit_order`)
    /// satisfies `f`, used by `hover::within_tracked`.
    pub(in crate::runtime::input) fn any_live_hit_id(
        &self,
        mut f: impl FnMut(NodeId) -> bool,
    ) -> bool {
        let mut found = false;
        self.for_each_live_hit_id(|id| {
            if !found && f(id) {
                found = true;
            }
        });
        found
    }

    /// Visits every live hit `NodeId` in ascending painter order (base `hits` plus eligible
    /// retained layer targets from the selected `PresentedFrame`), used by `hover::within_next` so
    /// `on_hover_change` fires accurately inside retained subtrees.
    pub(in crate::runtime::input) fn for_each_live_hit_id(&self, mut f: impl FnMut(NodeId)) {
        let slice = &self.hit.hits;
        if !self.paint.has_active_retained_layers() {
            for &(id, _) in slice {
                f(id);
            }
            return;
        }
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return;
        };
        let query = HitQuery::hover(Vec2::ZERO, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();
        for base_idx in 0..=base_len {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                for entry in frame.hit_order.iter().rev() {
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx {
                        continue;
                    }
                    if reg.check_layer(entry.layer, entry.layer_generation).is_ok()
                        && reg
                            .check_target(entry.target, entry.target_generation)
                            .is_ok()
                    {
                        f(NodeId(entry.target.0));
                    }
                }
            }
            if let Some(&(id, _)) = slice.get(base_idx) {
                f(id);
            }
        }
    }

    /// Returns merged `(NodeId, rect)` hits in ascending painter order for Windows
    /// `titlebar::window_drag_hits` (`Cow::Borrowed` with zero allocation when no retained layers
    /// are active), keeping retained controls above a titlebar drag region in `HTCLIENT`.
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
        let mut merged = Vec::with_capacity(base_len + frame.hit_order.len());
        for base_idx in 0..=base_len {
            for entry in frame.hit_order.iter().rev() {
                let Some(content) = bridge.content_for(entry.layer) else {
                    continue;
                };
                if content.hit_slot.min(base_len) != base_idx {
                    continue;
                }
                if reg.check_layer(entry.layer, entry.layer_generation).is_ok()
                    && reg
                        .check_target(entry.target, entry.target_generation)
                        .is_ok()
                {
                    merged.push((NodeId(entry.target.0), entry.clipped_rect.edges()));
                }
            }
            if let Some(&entry) = slice.get(base_idx) {
                merged.push(entry);
            }
        }
        Cow::Owned(merged)
    }

    /// Walks merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)` in
    /// exact reverse (front-to-back) global painter z-order, honoring fail-closed
    /// `overlay_occluders` and validating live target/layer generations.
    pub(in crate::runtime::input::hit) fn find_hit_with_presented<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return slice
                .iter()
                .enumerate()
                .rev()
                .find_map(|(k, &(id, r))| f(k, id, r));
        };
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();

        for base_idx in (0..=base_len).rev() {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                for entry in &frame.hit_order {
                    if !entry.clipped_rect.contains(point) {
                        continue;
                    }
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx || content.is_occluded_at(point) {
                        continue;
                    }
                    if reg
                        .check_layer(entry.layer, entry.layer_generation)
                        .is_err()
                        || reg
                            .check_target(entry.target, entry.target_generation)
                            .is_err()
                    {
                        continue;
                    }
                    if let Some(out) =
                        f(base_idx, NodeId(entry.target.0), entry.clipped_rect.edges())
                    {
                        return Some(out);
                    }
                }
            }
            if base_idx > 0 {
                let k = base_idx - 1;
                let (id, r) = slice[k];
                if let Some(out) = f(k, id, r) {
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
    /// in ascending (back-to-front) global painter z-order.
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
        let selected = bridge.select_frame_for_query(&query).ok();

        for base_idx in 0..=base_len {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                for entry in frame.hit_order.iter().rev() {
                    if !entry.clipped_rect.contains(point) {
                        continue;
                    }
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx || content.is_occluded_at(point) {
                        continue;
                    }
                    if reg
                        .check_layer(entry.layer, entry.layer_generation)
                        .is_err()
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
    /// order using the selected `PresentedFrame`'s exact translated/clipped geometry.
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

        for base_idx in (0..=base_len).rev() {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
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
                    let Some(content) = bridge.content_for(sample.id) else {
                        continue;
                    };
                    if content.wheel_slot.min(base_len) != base_idx
                        || content.is_occluded_at(point)
                        || reg.check_layer(sample.id, sample.generation).is_err()
                    {
                        continue;
                    }
                    let ox = sample.screen_bounds.x - sample.snapped_scroll_offset.x;
                    let oy = sample.screen_bounds.y - sample.snapped_scroll_offset.y;
                    for &(nid, local) in content.wheel_targets.iter().rev() {
                        let world = PresentRect::new(ox + local.x, oy + local.y, local.w, local.h);
                        if let Some(cr) = world.intersect(clip)
                            && cr.contains(point)
                            && let Some(out) = f(nid, cr.edges())
                        {
                            return Some(out);
                        }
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
    /// painter order using the selected `PresentedFrame`'s exact translated/clipped geometry.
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
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();

        for base_idx in (0..=base_len).rev() {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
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
                    let Some(content) = bridge.content_for(sample.id) else {
                        continue;
                    };
                    if content.help_slot.min(base_len) != base_idx
                        || content.is_occluded_at(point)
                        || reg.check_layer(sample.id, sample.generation).is_err()
                    {
                        continue;
                    }
                    let ox = sample.screen_bounds.x - sample.snapped_scroll_offset.x;
                    let oy = sample.screen_bounds.y - sample.snapped_scroll_offset.y;
                    for &(nid, local, link) in content.help_targets.iter().rev() {
                        let world = PresentRect::new(ox + local.x, oy + local.y, local.w, local.h);
                        if let Some(cr) = world.intersect(clip)
                            && cr.contains(point)
                            && contains(nid, cr.edges(), link)
                        {
                            return Some((nid, content.hit_slot, link));
                        }
                    }
                }
            }
            if base_idx > 0 {
                let (id, r, seq, link) = slice[base_idx - 1];
                if contains(id, r, link) {
                    return Some((id, seq, link));
                }
            }
        }
        None
    }

    /// Merges interactive `hits`, retained `PresentedFrame::hit_order`, and `drop_hits` at `(x, y)`
    /// in exact reverse (front-to-back) global painter order for `collect_hits_at(true, true)`.
    pub(in crate::runtime::input::hit) fn collect_hits_both_with_presented(
        &self,
        x: f32,
        y: f32,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
        out: &mut Vec<usize>,
    ) {
        let mut seen = HashSet::default();
        let mut push = |id: NodeId, r: [f32; 4]| {
            if self.hit_contains(id, r, x, y)
                && let Some(i) = resolve(id)
                && seen.insert(i)
            {
                out.push(i);
            }
        };
        let hits = &self.hit.hits;
        let drops = &self.hit.drop_hits;
        let base_len = hits.len();
        let mut di = drops.len();
        let point = Vec2::new(x, y);
        let bridge = self.paint.present.as_deref();
        let selected = bridge.and_then(|b| {
            b.select_frame_for_query(&HitQuery::hover(point, self.present_event_time_s()))
                .ok()
        });

        for base_idx in (0..=base_len).rev() {
            // Any drop targets emitted at `seq >= base_idx` sit above `hits[..base_idx]`.
            while di > 0 && drops[di - 1].2 > base_idx {
                di -= 1;
                let (id, r, _) = drops[di];
                push(id, r);
            }
            if let (Some(bridge), Some((frame, _, targets))) = (bridge, &selected) {
                let reg = targets.as_ref();
                for entry in &frame.hit_order {
                    if !entry.clipped_rect.contains(point) {
                        continue;
                    }
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx || content.is_occluded_at(point) {
                        continue;
                    }
                    if reg.check_layer(entry.layer, entry.layer_generation).is_ok()
                        && reg
                            .check_target(entry.target, entry.target_generation)
                            .is_ok()
                    {
                        push(NodeId(entry.target.0), entry.clipped_rect.edges());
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
    pub(in crate::runtime::input::hit) fn has_retained_node_hit_at(
        &self,
        id: NodeId,
        x: f32,
        y: f32,
    ) -> Option<bool> {
        let bridge = self.paint.present.as_deref()?;
        let content = bridge
            .contents
            .iter()
            .find(|c| c.targets.iter().any(|t| t.node_id == id))?;
        let point = Vec2::new(x, y);
        if content.is_occluded_at(point) {
            return Some(false);
        }
        let query = HitQuery::release(point, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            return Some(false);
        };
        let reg = targets.as_ref();
        let hit = frame.hit_order.iter().any(|entry| {
            entry.target.0 == id.0
                && entry.layer == content.layer_id
                && entry.clipped_rect.contains(point)
                && reg.check_layer(entry.layer, entry.layer_generation).is_ok()
                && reg
                    .check_target(entry.target, entry.target_generation)
                    .is_ok()
        });
        Some(hit)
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
}
