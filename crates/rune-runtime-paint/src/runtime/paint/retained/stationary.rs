//! Paint-time bracketing, validation, and `VirtualList::pinned_headers` admission helpers for
//! strictly-clamped (`StickyTopPhase::Clamped`) `.sticky_top` subtrees inside an active retained
//! layer capture (`PoseOnly` zero-upload fast path).

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use crate::present::{
    OpenRetainedCapture, POSE_MAX_STATIONARY_SPANS, PresentBridge, PresentedFrame,
    StationaryCapture, StationaryTargetSpans, stationary_spans_valid,
};
use crate::runtime::paint::state::PaintState;
use crate::runtime::scroll::sticky::StickyTopPhase;
use crate::runtime::{RuntimeCore, ScrollState};

#[inline]
fn preview_drawn_y(st: &ScrollState, env_scale: f32) -> f64 {
    let scale = if env_scale.is_finite() && env_scale > 0.0 {
        env_scale
    } else {
        1.0
    };
    let exact_f64 = st.offset + f64::from(st.slack.height());
    let (drawn_y, _) = st.drawn.draw(exact_f64, st.offset, st.pinned(), scale);
    drawn_y
}

/// Packs up to `POSE_MAX_STATIONARY_SPANS` active pinned sticky header row indices into the
/// inline fixed-size certificate buffer, returning `None` when the slice exceeds the cap.
#[inline]
#[doc(hidden)]
pub fn pack_pinned_headers(pinned: &[usize]) -> Option<([usize; POSE_MAX_STATIONARY_SPANS], u8)> {
    if pinned.len() > POSE_MAX_STATIONARY_SPANS {
        return None;
    }
    let mut out = [0usize; POSE_MAX_STATIONARY_SPANS];
    out[..pinned.len()].copy_from_slice(pinned);
    Some((out, pinned.len() as u8))
}

fn close_active_span(cap: &mut OpenRetainedCapture, ends: [usize; 5]) {
    let Some([node_idx, i0, h0, w0, hl0, o0]) = cap.stationary.active.take() else {
        return;
    };
    let [i1, h1, w1, hl1, o1] = ends;
    let rel = |a: usize, b: usize, base: usize| -> Option<[u32; 2]> {
        let s = u32::try_from(a.checked_sub(base)?).ok()?;
        let e = u32::try_from(b.checked_sub(base)?).ok()?;
        (e >= s).then_some([s, e])
    };
    let (Some(inst), Some(hit), Some(wheel), Some(help), Some(overlay)) = (
        rel(i0, i1, cap.inst_start),
        rel(h0, h1, cap.hit_start),
        rel(w0, w1, cap.wheel_start),
        rel(hl0, hl1, cap.help_start),
        rel(o0, o1, cap.overlay_start),
    ) else {
        cap.has_pose_blocking_descendants = true;
        return;
    };
    let slot = cap.stationary.count as usize;
    if slot >= POSE_MAX_STATIONARY_SPANS {
        cap.has_pose_blocking_descendants = true;
        return;
    }
    if slot > 0 {
        let p = slot - 1;
        if inst[0] < cap.stationary.inst_spans[p][1]
            || hit[0] < cap.stationary.hit_spans[p][1]
            || wheel[0] < cap.stationary.wheel_spans[p][1]
            || help[0] < cap.stationary.help_spans[p][1]
            || overlay[0] < cap.stationary.overlay_spans[p][1]
        {
            cap.has_pose_blocking_descendants = true;
            return;
        }
    }
    cap.stationary.nodes[slot] = node_idx;
    cap.stationary.inst_spans[slot] = inst;
    cap.stationary.hit_spans[slot] = hit;
    cap.stationary.wheel_spans[slot] = wheel;
    cap.stationary.help_spans[slot] = help;
    cap.stationary.overlay_spans[slot] = overlay;
    cap.stationary.count += 1;
}

impl PaintRetainedStationaryCoreExt for RuntimeCore {
    #[inline]
    fn retained_stationary_span_active(&self) -> bool {
        PresentBridge::ENABLED
            && self.tree.has_sticky
            && self
                .paint
                .present
                .as_deref()
                .and_then(|p| p.open_capture.as_ref())
                .is_some_and(|c| c.stationary.active.is_some())
    }

    #[inline]
    fn blocks_retained_keep_for_sticky_ancestor(&self, cap: &OpenRetainedCapture, i: usize) -> bool {
        self.tree.has_sticky
            && cap.fixed_viewport_box
            && cap.spec.scroll.is_some()
            && self.scroll.sticky_frame.is_ancestor(i)
    }

    #[inline]
    fn retained_stationary_span_exiting(&self, to_parent: Option<Option<usize>>) -> Option<usize> {
        let sticky_node = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .and_then(|c| c.stationary.active)
            .map(|a| a[0])?;
        if let Some(mut parent) = to_parent {
            while let Some(p) = parent {
                if p == sticky_node {
                    return None;
                }
                parent = self.tree.nodes[p].parent();
            }
        }
        Some(sticky_node)
    }

    #[cold]
    #[inline(never)]
    fn maybe_open_retained_stationary_span(&mut self, i: usize) {
        if !PresentBridge::ENABLED || self.tree.nodes[i].sticky.is_none() {
            return;
        }
        let Some((vp_idx, root_node, active_some, count, already_recorded)) = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .filter(|c| {
                c.children_active
                    && c.early_fallback.is_none()
                    && c.fixed_viewport_box
                    && c.spec.scroll.is_some()
                    && !c.has_pose_blocking_descendants
                    && i > c.node_index
            })
            .map(|c| {
                let n = (c.stationary.count as usize).min(POSE_MAX_STATIONARY_SPANS);
                (
                    c.node_index,
                    c.root_node,
                    c.stationary.active.is_some(),
                    c.stationary.count as usize,
                    c.stationary.nodes[..n].contains(&i),
                )
            })
        else {
            return;
        };
        if active_some || already_recorded {
            if let Some(cap) = self.paint.present.as_deref_mut().and_then(|p| p.open_capture.as_mut()) {
                cap.has_pose_blocking_descendants = true;
            }
            return;
        }
        let phase = self.scroll.scrolls.get(&root_node).map(|st| {
            let drawn_y = preview_drawn_y(st, self.env.scale);
            self.sticky_top_phase_for_node(vp_idx, i, st.offset, Some(drawn_y))
        });
        match phase {
            Some(Ok(StickyTopPhase::Clamped { .. })) => {
                let ends = [
                    i,
                    self.instances.len(),
                    self.hit.hits.len(),
                    self.hit.wheel_hits.len(),
                    self.hit.help_hits.len(),
                    self.hit.overlay_hits.len(),
                ];
                if let Some(cap) =
                    self.paint.present.as_deref_mut().and_then(|p| p.open_capture.as_mut())
                {
                    if count >= POSE_MAX_STATIONARY_SPANS {
                        cap.has_pose_blocking_descendants = true;
                    } else {
                        cap.stationary.active = Some(ends);
                    }
                }
            }
            Some(Ok(StickyTopPhase::Unstuck { .. } | StickyTopPhase::Pushed { .. })) => {}
            _ => {
                if let Some(cap) =
                    self.paint.present.as_deref_mut().and_then(|p| p.open_capture.as_mut())
                {
                    cap.has_pose_blocking_descendants = true;
                }
            }
        }
    }

    #[inline]
    fn close_retained_stationary_span_if_node(&mut self, node_index: usize) {
        if !PresentBridge::ENABLED {
            return;
        }
        let ends = [
            self.instances.len(),
            self.hit.hits.len(),
            self.hit.wheel_hits.len(),
            self.hit.help_hits.len(),
            self.hit.overlay_hits.len(),
        ];
        if let Some(cap) = self.paint.present.as_deref_mut().and_then(|p| p.open_capture.as_mut())
            && cap.stationary.active.is_some_and(|a| a[0] == node_index)
        {
            close_active_span(cap, ends);
        }
    }

    fn finalize_retained_stationary_spans(
        &self,
        cap: &mut OpenRetainedCapture,
        inst_start: usize,
    ) -> ([[u32; 2]; POSE_MAX_STATIONARY_SPANS], u8, StationaryTargetSpans) {
        close_active_span(
            cap,
            [
                self.instances.len(),
                self.hit.hits.len(),
                self.hit.wheel_hits.len(),
                self.hit.help_hits.len(),
                self.hit.overlay_hits.len(),
            ],
        );
        if cap.has_pose_blocking_descendants {
            cap.stationary.active = None;
            cap.stationary.count = 0;
            return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
        }
        let n = cap.stationary.count as usize;
        if n > POSE_MAX_STATIONARY_SPANS
            || (n > 0 && (!cap.fixed_viewport_box || cap.spec.scroll.is_none()))
        {
            cap.has_pose_blocking_descendants = true;
            cap.stationary.count = 0;
            return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
        }
        let inst_len = self.instances.len().saturating_sub(inst_start);
        let Ok(inst_len_u32) = u32::try_from(inst_len) else {
            cap.has_pose_blocking_descendants = true;
            return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
        };
        let mut spans = [[0u32; 2]; POSE_MAX_STATIONARY_SPANS];
        let mut span_count = 0u8;
        let mut targets = StationaryTargetSpans::EMPTY;
        targets.count = cap.stationary.count;
        let scroll_state = (n > 0)
            .then(|| self.scroll.scrolls.get(&cap.root_node))
            .flatten()
            .map(|st| {
                let drawn_y =
                    (!matches!(st.drawn, crate::runtime::PixelHold::Unseen)).then(|| st.drawn.y());
                (st.offset, drawn_y)
            });
        for k in 0..n {
            let node_idx = cap.stationary.nodes[k];
            let Some(node) = self.tree.nodes.get(node_idx) else {
                cap.has_pose_blocking_descendants = true;
                return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
            };
            targets.nodes[k] = node.id;
            let y_stick = scroll_state
                .and_then(|(offset, drawn_y)| {
                    if let Ok(StickyTopPhase::Clamped { y_stick, .. }) =
                        self.sticky_top_phase_for_node(cap.node_index, node_idx, offset, drawn_y)
                    {
                        Some(y_stick as f32)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    let drawn_y = scroll_state.map_or(0.0, |(offset, d)| d.unwrap_or(offset));
                    let base_stuck = self.scroll.stuck.get(node_idx).map_or(0.0, |s| s[1]);
                    (drawn_y - f64::from(base_stuck)) as f32
                });
            targets.y_stick_bits[k] =
                if y_stick == 0.0 || !y_stick.is_finite() { 0 } else { y_stick.to_bits() };
            targets.wheel[k] = cap.stationary.wheel_spans[k];
            targets.help[k] = cap.stationary.help_spans[k];
            targets.overlay[k] = cap.stationary.overlay_spans[k];
            let [s, e] = cap.stationary.inst_spans[k];
            if e > s {
                spans[span_count as usize] = [s, e];
                span_count += 1;
            }
        }
        if !stationary_spans_valid(&spans, span_count, 0, inst_len_u32) {
            cap.has_pose_blocking_descendants = true;
            return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
        }
        if !cap.has_pose_blocking_descendants
            && self.tree.has_sticky
            && cap.fixed_viewport_box
            && cap.spec.scroll.is_some()
            && let Some(st) = self.scroll.scrolls.get(&cap.root_node)
        {
            let drawn_y =
                (!matches!(st.drawn, crate::runtime::PixelHold::Unseen)).then(|| st.drawn.y());
            let viewport_idx = cap.node_index;
            let recorded = &cap.stationary.nodes[..n];
            if super::drawn_rects::for_each_sticky_descendant(self, viewport_idx, |j| {
                let dn = &self.tree.nodes[j];
                if dn.sticky.is_none() || dn.hidden() {
                    return Ok(());
                }
                if matches!(
                    self.sticky_top_phase_for_node(viewport_idx, j, st.offset, drawn_y),
                    Ok(StickyTopPhase::Clamped { .. })
                ) && self.paint.seen.get(j).copied().unwrap_or(false)
                    && !recorded.contains(&j)
                {
                    return Err(());
                }
                Ok(())
            })
            .is_err()
            {
                cap.has_pose_blocking_descendants = true;
                return ([[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, StationaryTargetSpans::EMPTY);
            }
        }
        debug_assert!(stationary_spans_valid(&spans, span_count, 0, inst_len_u32));
        (spans, span_count, targets)
    }

    #[inline]
    fn node_in_stationary_capture(
        &self,
        node_idx: usize,
        root_idx: usize,
        stationary: &StationaryCapture,
    ) -> bool {
        let n = (stationary.count as usize).min(POSE_MAX_STATIONARY_SPANS);
        if n == 0 {
            return false;
        }
        let roots = &stationary.nodes[..n];
        let mut cur = Some(node_idx);
        while let Some(idx) = cur {
            if roots.contains(&idx) {
                return true;
            }
            if idx == root_idx {
                break;
            }
            cur = self.tree.nodes[idx].parent();
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn virtual_pinned_headers_pose_ok(
        &self,
        viewport_idx: usize,
        list_idx: usize,
        list_path: &str,
        st: &ScrollState,
        v: &crate::el::virtual_list::VirtualList,
        eval_y: f64,
        use_explicit_y: bool,
    ) -> bool {
        let pinned = v.pinned_headers.as_slice();
        if pinned.is_empty() {
            return true;
        }
        if pinned.len() > POSE_MAX_STATIONARY_SPANS {
            return false;
        }
        let drawn_y = (!use_explicit_y).then(|| preview_drawn_y(st, self.env.scale));
        for &row_idx in pinned {
            let Some(key) = v.keys.get(row_idx) else {
                return false;
            };
            let row_path =
                crate::runtime::commit::path::node_path(list_path, Some(key.as_str()), 0);
            let Some(&id) = self.tree.path_ids.get(row_path.as_str()) else {
                return false;
            };
            let Some(&hdr_idx) = self.tree.node_index.get(&id) else {
                return false;
            };
            let hdr = &self.tree.nodes[hdr_idx];
            if hdr.parent() != Some(list_idx) || hdr.hidden() || hdr.sticky.is_none() {
                return false;
            }
            if !matches!(
                self.sticky_top_phase_for_node(viewport_idx, hdr_idx, eval_y, drawn_y),
                Ok(StickyTopPhase::Clamped { .. } | StickyTopPhase::Pushed { .. })
            ) {
                return false;
            }
        }
        true
    }

    /// Synchronizes `self.scroll.stuck` (and `self.scroll.sticky_nodes.painted`) for
    /// strictly-clamped stationary `.sticky_top` headers inside active retained layers against
    /// `frame`. While strictly clamped, `dy(y) = (y - y_stick).max(0.0)` evaluates directly from
    /// each header's exact `y_stick` instead of mixing the unsnapped capture-time sticky shift
    /// with the pixel-snapped `content.base_scroll_offset.y`, keeping `ElementInfo.stuck` and
    /// reveal occlusion (`stuck_cover_for`) exact during `PoseOnly` scrolling (including
    /// fractional captures returning to `y == 0.0`).
    fn sync_captured_stationary_stuck_for_frame(&mut self, frame: &PresentedFrame) {
        if !super::latch::used()
            || !self.tree.has_sticky
            || self.scroll.stuck.len() != self.tree.nodes.len()
        {
            return;
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return;
        };
        for content in &bridge.contents {
            let n = (content.stationary_targets.count as usize).min(POSE_MAX_STATIONARY_SPANS);
            if n == 0 {
                continue;
            }
            let Some(sample) = frame.layer(content.layer_id) else {
                continue;
            };
            let scroll_y = sample.snapped_scroll_offset.y;
            if !scroll_y.is_finite() {
                continue;
            }
            for k in 0..n {
                let id = content.stationary_targets.nodes[k];
                let Some(&idx) = self.tree.node_index.get(&id) else {
                    continue;
                };
                let Some(slot) = self.scroll.stuck.get_mut(idx) else {
                    continue;
                };
                let raw = scroll_y - content.stationary_targets.y_stick(k);
                let next = if raw.is_finite() && raw > 0.0 { raw } else { 0.0 };
                slot[1] = next;
                if next > 0.0 {
                    if !self.scroll.sticky_nodes.painted.contains(&idx) {
                        self.scroll.sticky_nodes.record_painted(idx);
                    }
                } else {
                    self.scroll.sticky_nodes.painted.retain(|&p| p != idx);
                }
            }
        }
    }
}

impl PaintStateRetainedStationaryExt for PaintState {
    /// Fails closed on the active retained capture whenever a layer fold or cached-layer
    /// truncation at `fold_abs` shifts or discards any open or recorded stationary span.
    #[inline]
    fn invalidate_retained_stationary_after(&mut self, fold_abs: usize) {
        if !super::latch::used() {
            return;
        }
        let Some(cap) = self.present.as_deref_mut().and_then(|p| p.open_capture.as_mut()) else {
            return;
        };
        if cap.has_pose_blocking_descendants {
            return;
        }
        let hits_active = cap.stationary.active.is_some_and(|a| fold_abs < a[1]);
        let n = (cap.stationary.count as usize).min(POSE_MAX_STATIONARY_SPANS);
        let fold_rel = fold_abs.saturating_sub(cap.inst_start);
        let hits_recorded =
            cap.stationary.inst_spans[..n].iter().any(|&[_, e]| (e as usize) > fold_rel);
        if hits_active || hits_recorded {
            cap.has_pose_blocking_descendants = true;
            cap.stationary.active = None;
            cap.stationary.count = 0;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintRetainedStationaryCoreExt {
    fn retained_stationary_span_active(&self) -> bool;
    fn blocks_retained_keep_for_sticky_ancestor(&self, cap: &OpenRetainedCapture, i: usize) -> bool;
    fn retained_stationary_span_exiting(&self, to_parent: Option<Option<usize>>) -> Option<usize>;
    fn maybe_open_retained_stationary_span(&mut self, i: usize);
    fn close_retained_stationary_span_if_node(&mut self, node_index: usize);
    fn finalize_retained_stationary_spans(
        &self,
        cap: &mut OpenRetainedCapture,
        inst_start: usize,
    ) -> ([[u32; 2]; POSE_MAX_STATIONARY_SPANS], u8, StationaryTargetSpans);
    fn node_in_stationary_capture(
        &self,
        node_idx: usize,
        root_idx: usize,
        stationary: &StationaryCapture,
    ) -> bool;
    fn virtual_pinned_headers_pose_ok(
        &self,
        viewport_idx: usize,
        list_idx: usize,
        list_path: &str,
        st: &ScrollState,
        v: &crate::el::virtual_list::VirtualList,
        eval_y: f64,
        use_explicit_y: bool,
    ) -> bool;
    fn sync_captured_stationary_stuck_for_frame(&mut self, frame: &PresentedFrame);
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintStateRetainedStationaryExt {
    fn invalidate_retained_stationary_after(&mut self, fold_abs: usize);
}