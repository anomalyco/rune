//! Arm-time paint-slot certification, self-certifying 128-byte template verification, same-frame
//! hit/drawn/scene synchronization, event-time input lookup, and late-rejection reconciliation for
//! declarative vertical native scrollbars attached to retained `PoseOnly` viewports.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use rune_motion::{NodeId, Rect as MRect};
use rune_paint::{Kind, NO_CLIP};
use rune_present::{
    ArmedScrollChrome, EvaluatedScrollChrome, FrameId, PoseRejectReason, RetainedLayerContent,
};

#[doc(hidden)] pub mod fade;

use crate::present::{CapturedLayer, FallbackReason, LayerTraits, ScrollChromeDriver};
use crate::runtime::{AnimSource, RuntimeCore};
use crate::runtime::scroll_mode::{self, Event as ModeEvent};

/// Pre-paint structural and ancestor facts shared by `scroll_chrome_blocks_open` and
/// `try_build_armed_scroll_chrome`.
#[doc(hidden)] pub struct ScrollChromePrecheck {
    s: f32,
    arm_logical_scroll_y: f32,
    outer_origin: [f64; 2],
    track_idx: usize,
    track_end: usize,
    slot_idx: usize,
    thumb_idx: usize,
    strip_idx: Option<usize>,
    hover_strip_idx: Option<usize>,
}

impl PaintRetainedChromeCoreExt for RuntimeCore {
    /// Pre-commit check run inside `take_retained_fallback_retry` (after all nodes and sibling
    /// scrollbars have painted on the first pass): if any stationary idle scrollport fails
    /// post-paint scroll-chrome certification, requests a clean same-frame ordinary paint retry
    /// rather than splicing instances back with stale auxiliary indices.
    fn request_retry_for_uncertified_scroll_chrome(&mut self) {
        if self.paint.is_snapshot() {
            return;
        }
        let n_captures = self
            .paint
            .present
            .as_deref()
            .map_or(0, |p| p.frame_captures.len());
        let mut retry_entries = Vec::new();
        for idx in 0..n_captures {
            let Some((layer_id, root_node, base_scroll, half_span)) =
                self.paint.present.as_deref().and_then(|p| {
                    match p.frame_captures.get(idx)? {
                        CapturedLayer::Eligible { spec, content }
                            if content.painted_coverage.fixed_viewport_box
                                && spec.scroll.is_some()
                                && spec.scroll_impulse.is_none()
                                && !p.fallback_pose_for(spec).has_active_motion =>
                        {
                            Some((
                                spec.id,
                                content.root_node,
                                [content.base_scroll_offset.x, content.base_scroll_offset.y],
                                [
                                    content.base_bounds.w.max(1.0),
                                    content.base_bounds.h.max(1.0),
                                ],
                            ))
                        }
                        _ => None,
                    }
                })
            else {
                continue;
            };
            let Some(&vp_idx) = self.tree.node_index.get(&root_node) else {
                continue;
            };
            let Some(driver) = self.tree.nodes[vp_idx]
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.scroll_chrome.clone())
            else {
                continue;
            };
            let certified = self.paint.present.as_deref().and_then(|bridge| {
                match bridge.frame_captures.get(idx)? {
                    CapturedLayer::Eligible { content, .. } => self.try_build_armed_scroll_chrome(
                        vp_idx,
                        driver.as_ref(),
                        content,
                        &bridge.chrome_paint_spans,
                    ),
                    CapturedLayer::Fallback { .. } => None,
                }
            });
            if certified.is_none() {
                let memo_key = self.scroll_chrome_memo_key(vp_idx);
                retry_entries.push((layer_id, base_scroll, half_span, memo_key));
            }
        }
        if !retry_entries.is_empty() {
            for &(id, base_scroll, half_span, memo_key) in &retry_entries {
                self.record_close_ineligible_memo(
                    id,
                    base_scroll,
                    half_span,
                    LayerTraits::SUPPORTED_2D,
                    FallbackReason::StickyOverlap,
                );
                self.record_chrome_memo_key(id, memo_key);
            }
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                for (id, _, _, _) in retry_entries {
                    if !bridge.fallback_fresh_ids.iter().any(|&(fid, _)| fid == id) {
                        bridge
                            .fallback_fresh_ids
                            .push((id, FallbackReason::StickyOverlap));
                    }
                }
                bridge.retry_fallback_build = true;
            }
        }
    }

    /// Certifies or rejects fail-closed every eligible captured retained layer that owns a
    /// declarative [`ScrollChromeDriver`] right before `PresentBridge::commit_captures` runs
    /// (while `self.instances` holds the exact non-retained base stream).
    fn certify_captured_scroll_chrome(&mut self) {
        let n_captures = self
            .paint
            .present
            .as_deref()
            .map_or(0, |p| p.frame_captures.len());
        for idx in 0..n_captures {
            let root_node = {
                let Some(bridge) = self.paint.present.as_deref() else {
                    return;
                };
                match &bridge.frame_captures[idx] {
                    CapturedLayer::Eligible { content, .. } => content.root_node,
                    CapturedLayer::Fallback { .. } => continue,
                }
            };
            let Some(&vp_idx) = self.tree.node_index.get(&root_node) else {
                continue;
            };
            let driver = self.tree.nodes[vp_idx]
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.scroll_chrome.clone());
            let Some(driver) = driver else {
                continue;
            };

            let certified = {
                let Some(bridge) = self.paint.present.as_deref() else {
                    return;
                };
                match &bridge.frame_captures[idx] {
                    CapturedLayer::Eligible { content, .. } => self.try_build_armed_scroll_chrome(
                        vp_idx,
                        driver.as_ref(),
                        content,
                        &bridge.chrome_paint_spans,
                    ),
                    CapturedLayer::Fallback { .. } => None,
                }
            };

            match certified {
                Some(armed) => {
                    if let Some(CapturedLayer::Eligible { content, .. }) = self
                        .paint
                        .present
                        .as_deref_mut()
                        .and_then(|p| p.frame_captures.get_mut(idx))
                    {
                        content.scroll_chrome = Some(armed);
                    }
                }
                None => {
                    if let Some(CapturedLayer::Eligible { content, .. }) = self
                        .paint
                        .present
                        .as_deref_mut()
                        .and_then(|p| p.frame_captures.get_mut(idx))
                    {
                        // Fail-closed: never scroll a viewport in `PoseOnly` while leaving an
                        // attached scrollbar frozen, uncertified, or hidden with no GPU slot.
                        content.scroll_chrome = None;
                        content.painted_coverage.has_pose_blocking_descendants = true;
                    }
                }
            }
        }
    }

    /// Shared pre-paint structural and ancestor check for declarative vertical native scrollbars.
    /// Used both at capture open (`retained/passthrough.rs`) to skip overscan capture up front on
    /// uncertifiable bars, and at arm certification (`try_build_armed_scroll_chrome`) to keep both
    /// gates bit-for-bit aligned.
    fn precheck_scroll_chrome_open(
        &self,
        vp_idx: usize,
        driver: &dyn ScrollChromeDriver,
    ) -> Option<(crate::present::VerticalNativeBarSnapshot, ScrollChromePrecheck)> {
        let vp_node = &self.tree.nodes[vp_idx];
        if vp_node.hidden()
            || vp_node.inert()
            || self.subtree_exiting(vp_idx)
            || vp_node
                .handlers
                .get()
                .is_some_and(|h| h.on_scroll_offset.is_some() || h.on_scroll_offset_tx.is_some())
        {
            return None;
        }
        let st = self.scroll.scrolls.get(&vp_node.id)?;
        if st.slack.height().abs() > 1e-5 {
            return None;
        }
        let snap = driver.snapshot_vertical_native(self.now_clock())?;
        let s = if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            return None;
        };

        let outer_idx = vp_node.parent()?;
        let outer_node = &self.tree.nodes[outer_idx];
        if outer_node.hidden() || outer_node.inert() || self.subtree_exiting(outer_idx) {
            return None;
        }
        let outer_inh = *self.paint.inh_scratch.get(outer_idx)?;
        let outer_cold = self.paint.inh_cold_of(&outer_inh);
        let outer_mod = self.paint.inh_mod_of(&outer_inh);
        if outer_mod.turn != 0
            || (outer_mod.scale - 1.0).abs() > 1e-5
            || outer_inh.in_cache()
            || outer_inh.skip_paint()
            || outer_inh.held_moving()
            || outer_inh.snap_off()
            || outer_inh.snap_shifted()
            || outer_cold.in_scroll
            || outer_cold.snap_layer != 0
            || outer_cold.snap_parent.is_some()
            || outer_cold.snap_offset != [0.0; 2]
            || outer_cold.paint_fade != [0.0; 4]
            || outer_cold.rounded.is_some()
            || outer_cold.color_matrix.is_some()
            || (outer_cold.brightness - 1.0).abs() > 1e-5
            || outer_cold.blur != 0.0
        {
            return None;
        }

        let outer_exact = self.scene.exact_rect(outer_node.id)?;
        let outer_origin_x = f64::from(outer_exact.x);
        let outer_origin_y = self
            .scene
            .exact_y_f64(outer_node.id)
            .unwrap_or_else(|| f64::from(outer_exact.y));

        // Locate the single vertical `"scroll-bar"` direct child of `outer_idx` strictly in suffix
        // (`track_idx > vp_idx`), rejecting any horizontal `"scroll-bar-x"` twin.
        let n_nodes = self.tree.nodes.len();
        let mut track_idx: Option<usize> = None;
        for j in (outer_idx + 1)..n_nodes {
            if !self.is_descendant_of(j, outer_idx) {
                break;
            }
            if self.tree.nodes[j].parent() == Some(outer_idx) {
                match self.tree.nodes[j].key.as_deref() {
                    Some("scroll-bar") => {
                        if track_idx.is_some() || j <= vp_idx {
                            return None;
                        }
                        track_idx = Some(j);
                    }
                    Some("scroll-bar-x") => return None,
                    _ => {}
                }
            }
        }
        let track_idx = track_idx?;
        if snap.visible && snap.overlay {
            let track_opacity = self
                .scene
                .get(self.tree.nodes[track_idx].id, rune_motion::prop::OPACITY)
                .unwrap_or(1.0);
            if track_opacity <= 0.001 {
                return None;
            }
        }
        let mut track_end = track_idx + 1;
        while track_end < n_nodes && self.is_descendant_of(track_end, track_idx) {
            track_end += 1;
        }

        let mut slot_idx: Option<usize> = None;
        let mut thumb_idx: Option<usize> = None;
        let mut strip_idx: Option<usize> = None;
        let mut hover_strip_idx: Option<usize> = None;
        for j in track_idx..track_end {
            let node = &self.tree.nodes[j];
            if self.subtree_exiting(j)
                || self.chrome_node_has_blocking_anim(j == track_idx, node, snap.overlay)
            {
                return None;
            }
            match node.key.as_deref() {
                Some("thumb-slot") if node.parent() == Some(track_idx) => {
                    if slot_idx.replace(j).is_some() {
                        return None;
                    }
                }
                Some("thumb") if Some(j) != slot_idx && node.parent() == slot_idx => {
                    if thumb_idx.replace(j).is_some() {
                        return None;
                    }
                }
                Some("press-strip")
                    if node.parent() == Some(track_idx) || node.parent() == slot_idx =>
                {
                    if strip_idx.replace(j).is_some() {
                        return None;
                    }
                }
                Some("press-hover")
                    if node.parent() == Some(track_idx) || node.parent() == slot_idx =>
                {
                    if hover_strip_idx.replace(j).is_some() {
                        return None;
                    }
                }
                Some("arrow-start" | "arrow-end") => return None,
                _ => {}
            }
        }
        Some((
            snap,
            ScrollChromePrecheck {
                s,
                arm_logical_scroll_y: st.offset as f32,
                outer_origin: [outer_origin_x, outer_origin_y],
                track_idx,
                track_end,
                slot_idx: slot_idx?,
                thumb_idx: thumb_idx?,
                strip_idx,
                hover_strip_idx,
            },
        ))
    }

    fn try_build_armed_scroll_chrome(
        &self,
        vp_idx: usize,
        driver: &dyn ScrollChromeDriver,
        content: &RetainedLayerContent,
        fallback_spans: &[(NodeId, u32, u32, bool)],
    ) -> Option<ArmedScrollChrome> {
        let (
            snap,
            ScrollChromePrecheck {
                s,
                arm_logical_scroll_y,
                outer_origin,
                track_idx,
                track_end,
                slot_idx,
                thumb_idx,
                strip_idx,
                hover_strip_idx,
            },
        ) = self.precheck_scroll_chrome_open(vp_idx, driver)?;
        let hit_start = content.hit_slot.min(self.hit.hits.len());
        let press_idx = if let Some(hsi) = hover_strip_idx
            && (self.hit.hits[hit_start..]
                .iter()
                .any(|&(id, _)| id == self.tree.nodes[hsi].id)
                || (snap.overlay
                    && self
                        .scene
                        .store()
                        .is_animating(self.tree.nodes[hsi].id, rune_motion::prop::OPACITY)))
        {
            hsi
        } else {
            match strip_idx {
                Some(si) => si,
                None if snap.spec.thumb_only => slot_idx,
                None => track_idx,
            }
        };

        // Prove actual emitted suffix slot(s) in `self.instances` (never infer from sibling order).
        // Note: `self.paint.keep.in_lifted` remains `true` after Pass 1 whenever any unrelated
        // lifted popover/tooltip/modal exists in the window; read Pass 0 `keep.recs` whenever
        // `recording` is on while rejecting fail-closed if any node in `track_idx..track_end`
        // itself painted in Pass 1 (`fallback_spans`).
        let (track_inst_count, thumb_slot_opt) = if self.paint.keep.or_init().recording {
            for j in track_idx..track_end {
                let nid = self.tree.nodes[j].id;
                if fallback_spans.iter().any(|&(sid, _, _, _)| sid == nid) {
                    return None;
                }
            }
            let tr_rec = self.paint.keep.or_init().recs.get(track_idx)?;
            let th_rec = self.paint.keep.or_init().recs.get(thumb_idx)?;
            if tr_rec.capture_slot() != 0 || th_rec.capture_slot() != 0 {
                return None;
            }
            let ex = &self.paint.keep.or_init().rec_extras;
            let (tr, th) = (tr_rec.inst(ex), th_rec.inst(ex));
            if tr[1] < tr[0] || th[1] < th[0] || th[0] < tr[0] || th[1] > tr[1] {
                return None;
            }
            let total = tr[1] - tr[0];
            let thumb_only_one = (th[1] - th[0] == 1).then_some(th[0]);
            (total, thumb_only_one)
        } else {
            let mut total = 0u32;
            let mut thumb_span: Option<(u32, u32)> = None;
            for j in track_idx..track_end {
                let nid = self.tree.nodes[j].id;
                for &(sid, start, end, opened_layer) in fallback_spans {
                    if sid == nid {
                        if opened_layer || end < start {
                            return None;
                        }
                        total = total.saturating_add(end - start);
                        if j == thumb_idx {
                            thumb_span = Some((start, end));
                        }
                    }
                }
            }
            let one = thumb_span.and_then(|(a, b)| (b - a == 1).then_some(a));
            (total, one)
        };

        let (base_thumb_slot, thumb_template) = if !snap.visible {
            if track_inst_count != 0 {
                return None;
            }
            (None, None)
        } else {
            if track_inst_count != 1 {
                return None;
            }
            let base_slot = thumb_slot_opt?;
            let slot_usize = base_slot as usize;
            if slot_usize < content.z_slot || slot_usize >= self.instances.len() {
                return None;
            }
            let inst = self.instances[slot_usize];
            if inst.kind() != Some(Kind::Rect) || inst.fade != [0; 4] {
                return None;
            }
            (Some(base_slot), Some(inst))
        };

        let slot_inh = *self.paint.inh_scratch.get(slot_idx)?;
        let press_parent = self.tree.nodes[press_idx].parent();
        let press_clip_px = press_parent
            .and_then(|p| self.paint.inh_scratch.get(p))
            .map_or(NO_CLIP, |h| self.paint.inh_clip_of(h));
        let hit_clip_pt = press_clip_px.map(|v| v / s);

        let armed = ArmedScrollChrome {
            spec: snap.spec,
            outer_origin,
            pinh_dxy: [slot_inh.dx, slot_inh.dy],
            pinh_rigid: slot_inh.rigid,
            hit_clip_pt,
            dpi_scale: s,
            arm_logical_scroll_y,
            arm_base_scroll_y: content.base_scroll_offset.y,
            overlay: snap.overlay,
            track_node: self.tree.nodes[track_idx].id,
            slot_node: self.tree.nodes[slot_idx].id,
            thumb_node: self.tree.nodes[thumb_idx].id,
            press_node: self.tree.nodes[press_idx].id,
            base_thumb_slot,
            thumb_template,
        };

        // Self-certifying arm proof: our pure fast evaluator must reproduce the arm frame's
        // actual 128-byte thumb `Instance` and suffix `HitState::hits` rectangle bit-for-bit!
        let eval = armed.evaluate(arm_logical_scroll_y)?;
        if snap.visible {
            let eval_inst = eval.thumb_instance?;
            let actual_inst = thumb_template?;
            if bytemuck::bytes_of(&eval_inst) != bytemuck::bytes_of(&actual_inst) {
                return None;
            }
            let press_id = armed.press_node;
            let hit_start = content.hit_slot.min(self.hit.hits.len());
            let actual_hit = self.hit.hits[hit_start..]
                .iter()
                .rev()
                .find(|&&(id, _)| id == press_id)
                .map(|&(_, r)| r);
            match actual_hit {
                Some(actual) => {
                    if !(0..4).all(|k| (actual[k] - eval.press_hit_rect_pt[k]).abs() <= 1e-2) {
                        return None;
                    }
                }
                None => {
                    let hit_gated_off = armed.overlay
                        && self
                            .paint
                            .inh_scratch
                            .get(press_idx)
                            .is_some_and(|h| self.paint.inh_mod_of(h).hit_opacity <= 0.001);
                    if !hit_gated_off {
                        return None;
                    }
                }
            }
        }

        Some(armed)
    }

    /// Commits a same-frame [`EvaluatedScrollChrome`] into `Bar`, `Scene`, `PaintKeep`,
    /// `PaintState::drawn`, and `HitState` with zero heap allocation and zero `live_pending` wake.
    fn apply_evaluated_scroll_chrome(
        &mut self,
        root_node: NodeId,
        chrome: &ArmedScrollChrome,
        eval: &EvaluatedScrollChrome,
        consume_scroll_mode: bool,
        geom_changed: bool,
    ) {
        let Some(&vp_idx) = self.tree.node_index.get(&root_node) else {
            return;
        };
        let driver = self.tree.nodes[vp_idx]
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.clone());
        let Some((x_off, max, source)) = self.scroll.scrolls.get_mut(&root_node).map(|st| {
            let src = if consume_scroll_mode {
                match scroll_mode::step(&mut st.mode, ModeEvent::Take)
                    .into_iter()
                    .next()
                {
                    Some(scroll_mode::Effect::Tell { source, .. }) => source,
                    None => crate::ScrollSource::Direct,
                }
            } else {
                crate::ScrollSource::None
            };
            (st.x.offset as f32, [st.x.max as f32, st.max as f32], src)
        }) else {
            return;
        };
        let at =
            self.build_viewport_scroll_pos(vp_idx, [x_off, eval.logical_scroll_y], max, source);
        if let Some(st) = self.scroll.scrolls.get_mut(&root_node) {
            if consume_scroll_mode {
                st.chrome_watch.note_pose_told(at);
            } else {
                // Input-time sync applied an earlier or rolled-back `PresentedFrame`; clear
                // `chrome_watch` so the next full frame re-runs `on_normal_scroll` against
                // authoritative `ScrollState` instead of leaving `Bar`/`Scene` stuck.
                st.chrome_watch.clear_told();
            }
        }
        if !geom_changed {
            return;
        }
        if let Some(driver) = driver {
            let now = self.now_clock();
            driver.commit_pose_scroll(
                at,
                eval.slot_local_rect,
                eval.thumb_local_rect,
                chrome.overlay,
                now,
            );
            if driver.post_pose_hold_wake_at(now).is_some() {
                self.sync_retained_scroll_hold_wake();
            }
        }
        if consume_scroll_mode
            && chrome.overlay
            && self
                .scene
                .store()
                .target(chrome.track_node, rune_motion::prop::OPACITY)
                .is_some_and(|t| t < 0.5)
            && self
                .scene
                .get(chrome.track_node, rune_motion::prop::OPACITY)
                .unwrap_or(0.0)
                >= 0.999
        {
            self.scene
                .snap(chrome.track_node, rune_motion::prop::OPACITY, 1.0);
            if self.scene.store().active_len() == 0 {
                let rem = self.motion.anim_sources() & !AnimSource::TRACKS;
                self.motion.set_anim_sources(rem);
            }
        }

        self.scene.land_frame(
            chrome.slot_node,
            MRect::new(
                eval.slot_local_rect[0],
                eval.slot_local_rect[1],
                eval.slot_local_rect[2].max(0.0),
                eval.slot_local_rect[3].max(0.0),
            ),
        );
        self.scene.land_frame(
            chrome.thumb_node,
            MRect::new(
                eval.thumb_local_rect[0],
                eval.thumb_local_rect[1],
                eval.thumb_local_rect[2].max(0.0),
                eval.thumb_local_rect[3].max(0.0),
            ),
        );
        if chrome.spec.thumb_only && chrome.press_node != chrome.slot_node {
            self.scene.land_frame(
                chrome.press_node,
                MRect::new(
                    0.0,
                    0.0,
                    eval.slot_local_rect[2].max(0.0),
                    eval.slot_local_rect[3].max(0.0),
                ),
            );
        }
        self.scene.present();
        self.paint
            .record_moved([chrome.slot_node, chrome.thumb_node, chrome.press_node]);

        let mut drawn_changed = false;
        if let Some(&si) = self.tree.node_index.get(&chrome.slot_node)
            && let Some(d) = self.paint.drawn.get_mut(si)
        {
            if d.map(f32::to_bits) != eval.slot_drawn_xywh_pt.map(f32::to_bits) {
                *d = eval.slot_drawn_xywh_pt;
                drawn_changed = true;
            }
        }
        if let Some(&ti) = self.tree.node_index.get(&chrome.thumb_node)
            && let Some(d) = self.paint.drawn.get_mut(ti)
        {
            if d.map(f32::to_bits) != eval.thumb_drawn_xywh_pt.map(f32::to_bits) {
                *d = eval.thumb_drawn_xywh_pt;
                drawn_changed = true;
            }
        }
        if !chrome.spec.thumb_only && drawn_changed {
            self.paint.bump_drawn_gen();
        }
        if chrome.spec.thumb_only {
            if let Some(&pi) = self.tree.node_index.get(&chrome.press_node)
                && let Some(d) = self.paint.drawn.get_mut(pi)
            {
                if d.map(f32::to_bits) != eval.press_drawn_xywh_pt.map(f32::to_bits) {
                    *d = eval.press_drawn_xywh_pt;
                    drawn_changed = true;
                }
            }
            if drawn_changed {
                self.paint.bump_drawn_gen();
            }
            let press_id = chrome.press_node;
            let hit_rect = eval.press_hit_rect_pt;
            let mut changed = false;
            for (id, rect) in &mut self.hit.hits {
                if *id == press_id {
                    *rect = hit_rect;
                    changed = true;
                }
            }
            for (id, rect) in &mut self.hit.wheel_hits {
                if *id == press_id {
                    *rect = hit_rect;
                    changed = true;
                }
            }
            if changed {
                self.hit.invalidate_grids();
            }
        }
    }

    /// Synchronizes certified scroll-chrome hit/drawn geometry and saved `ScrollPos` to the exact
    /// [`crate::present::PresentedFrame`] visible at `present_event_time_s()` right before pointer
    /// hit-testing or drag dispatch (O(1) no-op when unchanged or no retained pose chrome is active).
    #[cold] #[inline(never)]
    fn sync_presented_scroll_chrome_for_input_impl(&mut self) {
        if self.pointer.captured() || !self.paint.has_active_retained_layers() {
            return;
        }
        let needs = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.needs_input_chrome_sync());
        if !needs {
            return;
        }
        let event_time_s = self.present_event_time_s();
        let sampled = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|b| b.sync_input_chrome_at(event_time_s));
        if let Some((root_node, chrome, eval)) = sampled {
            self.apply_evaluated_scroll_chrome(root_node, &chrome, &eval, false, true);
        }
    }

    /// Clears `chrome_watch` on the active retained scroll root when a prepared `PoseOnly` frame
    /// is retired without settling so the next full frame re-dispatches `on_normal_scroll`.
    #[cold] #[inline(never)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn clear_retained_pose_chrome_watch_impl(&mut self) {
        let root_id = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.contents.first().map(|c| c.root_node));
        if let Some(id) = root_id
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
        {
            st.chrome_watch.clear_told();
        }
    }

    /// Reconciles full content and scroll chrome synchronously after a prepared `PosePlan` is
    /// rejected late by the GPU bridge, ensuring zero stale suffix chrome and zero double scroll.
    #[cold] #[inline(never)] fn reconcile_retired_pose_frame_impl(&mut self) {
        if !self.tree.built || !self.tree.built_matches() {
            return;
        }
        self.clear_retained_pose_chrome_watch();
        let had_unrelated_wake = self.live_pending();
        if self.tell_scroll_offsets(false) {
            if !had_unrelated_wake {
                let _ = self.take_live_wake();
            }
            let _ = self.latch_live(true);
            self.scene.present();
        }
        self.paint.keep.or_insert().off_once = true;
        self.build();
        let _ = self.write_drawn_rects();
        self.sync_captured_drawn_rects_latest();
    }

    /// Retires a failed staged `PoseOnly` frame and reconciles full paint + scroll chrome so
    /// falling through to `prepare_ui` + `draw` renders authoritative content and chrome together.
    #[cold] #[inline(never)] fn retire_and_reconcile_failed_pose_impl(
        &mut self,
        encoded_frame_id: FrameId,
        reason: PoseRejectReason,
    ) {
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.note_pose_submit_failed(encoded_frame_id, reason);
        }
        self.reconcile_retired_pose_frame();
    }

}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedChromeCoreExt {
    fn request_retry_for_uncertified_scroll_chrome(&mut self);
    fn certify_captured_scroll_chrome(&mut self);
    fn precheck_scroll_chrome_open(&self, vp_idx: usize, driver: &dyn ScrollChromeDriver) -> Option<(crate::present::VerticalNativeBarSnapshot, ScrollChromePrecheck)>;
    fn try_build_armed_scroll_chrome(&self, vp_idx: usize, driver: &dyn ScrollChromeDriver, content: &RetainedLayerContent, fallback_spans: &[(NodeId, u32, u32, bool)]) -> Option<ArmedScrollChrome>;
    fn apply_evaluated_scroll_chrome(&mut self, root_node: NodeId, chrome: &ArmedScrollChrome, eval: &EvaluatedScrollChrome, consume_scroll_mode: bool, geom_changed: bool);
    fn sync_presented_scroll_chrome_for_input_impl(&mut self);
    fn clear_retained_pose_chrome_watch_impl(&mut self);
    fn reconcile_retired_pose_frame_impl(&mut self);
    fn retire_and_reconcile_failed_pose_impl(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason);
}
