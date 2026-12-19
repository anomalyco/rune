//! Retained-layer cycle slot shifting and in-place `loop_step` mirroring into stationary
//! `CompositingMode::Direct` `RetainedLayerContent::instances` buffers.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::*;

#[inline]
fn rect_inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner.iter().all(|v| v.is_finite() && v.abs() < 1e6)
        && inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[2] <= outer[2]
        && inner[3] <= outer[3]
}

#[inline]
fn f32_4_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

#[inline]
fn inst_clip_fade_eq(a: &Instance, b: &Instance) -> bool {
    f32_4_bits_eq(a.clip, b.clip) && a.fade == b.fade
}

#[inline]
fn inst_body_eq(a: &Instance, b: &Instance) -> bool {
    f32_4_bits_eq(a.rect, b.rect)
        && f32_4_bits_eq(a.radii, b.radii)
        && f32_4_bits_eq(a.fill, b.fill)
        && f32_4_bits_eq(a.border, b.border)
        && f32_4_bits_eq(a.params, b.params)
        && f32_4_bits_eq(a.uv, b.uv)
}

#[inline]
fn retained_slide_slice_safe(
    sl: &super::super::super::slide::Slide,
    raw_slice: &[Instance],
    comp_slice: &[Instance],
    outer_clip_px: [f32; 4],
) -> bool {
    if raw_slice.len() != comp_slice.len()
        || raw_slice
            .iter()
            .zip(comp_slice)
            .any(|(raw, comp)| !inst_clip_fade_eq(raw, comp))
    {
        return false;
    }
    match sl.counter_outer_clip() {
        Some(counter_outer) => {
            rect_inside(counter_outer, outer_clip_px)
                || raw_slice.iter().all(|q| {
                    q.fade != [0; 4]
                        && q.quad_bounds()
                            .is_some_and(|qb| rect_inside(qb, outer_clip_px))
                })
        }
        None => raw_slice.iter().all(|q| rect_inside(q.clip, outer_clip_px)),
    }
}

impl PaintCycleStepRetainedCoreExt for RuntimeCore {
    /// Closes an open `Slide` wholly owned by `cap` right before `close_open_retained_capture`
    /// inspects/drains the capture slice, so a last-child shimmer inside a retained layer closes
    /// with its pre-drain instance end while boundary-crossing slides still trip `retained_conflict`.
    fn close_retained_capture_slide(
        &mut self,
        cap: &crate::present::OpenRetainedCapture,
    ) {
        let Some(k) = self.paint.keep.or_init().cycles.open else {
            return;
        };
        let sl_window = self.paint.keep.or_init().cycles.slides[k].window;
        let inside_cap = if sl_window == cap.node_index {
            !cap.fixed_viewport_box
        } else {
            self.tree.contains_descendant(cap.node_index, sl_window)
        };
        if inside_cap {
            self.paint.close_slide(self.instances.len(), self.env.scale);
        }
    }

    /// Revalidates every retained-owned `Slide` against the live `PresentBridge` frame before
    /// `loop_step` or `try_patch_quiet_loops` mutates `self.instances`, failing closed if a
    /// same-fingerprint recomposition (`SetTranslation`, `SetClip`, `SetOpacity`) invalidated the
    /// stationary `Direct` pose or tightened `outer_clip_px` onto the slide's instances.
    fn retained_slides_pose_valid(&self) -> bool {
        let slides = &self.paint.keep.or_init().cycles.slides;
        if slides.is_empty() || !self.paint.has_active_retained_layers() {
            return true;
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return true;
        };
        if !bridge.has_active_layers() {
            return true;
        }
        let Some(frame) = bridge.latest_frame() else {
            return false;
        };
        if bridge.last_composited_frame_id() != Some(frame.frame_id) {
            return false;
        }
        let owner_capture = |node_idx: usize| -> Option<usize> {
            let mut cur = Some(node_idx);
            while let Some(idx) = cur {
                for (ci, content) in bridge.contents.iter().enumerate() {
                    if self.tree.node_index.get(&content.root_node).copied() == Some(idx) {
                        return (!content.painted_coverage.fixed_viewport_box || node_idx != idx)
                            .then_some(ci);
                    }
                }
                cur = self.tree.get_node(idx).and_then(|n| n.parent());
            }
            None
        };
        for sl in slides {
            let Some(ci) = owner_capture(sl.window) else {
                continue;
            };
            let content = &bridge.contents[ci];
            let Some(sample) = frame.layer(content.layer_id) else {
                return false;
            };
            if sample.compositing != crate::present::CompositingMode::Direct
                || !sample.is_visible()
                || sample.has_active_motion
            {
                return false;
            }
            let (dx, dy) = crate::present::sample_translation_px(sample, content, frame.dpi_scale);
            if dx != 0.0 || dy != 0.0 {
                return false;
            }
            let Some(outer_clip_px) = rune_present::composite::sample_outer_clip_px(
                sample,
                frame.viewport,
                frame.dpi_scale,
            ) else {
                return false;
            };
            let comp_start = bridge.composited_offset_for_capture(content.z_slot, ci);
            let comp_end = bridge.composited_offset_for_capture(content.z_slot, ci + 1);
            let len = content.instances.len();
            if len == 0
                || comp_end.saturating_sub(comp_start) != len
                || bridge.shifts.base_index_for(comp_start).is_some()
                || sl.instances.start < comp_start
                || sl.instances.end > comp_end
                || sl.instances.start > sl.instances.end
            {
                return false;
            }
            let local_start = sl.instances.start - comp_start;
            let local_end = sl.instances.end - comp_start;
            let (Some(raw_slice), Some(comp_slice)) = (
                content.instances.get(local_start..local_end),
                self.instances.get(sl.instances.clone()),
            ) else {
                return false;
            };
            if !retained_slide_slice_safe(sl, raw_slice, comp_slice, outer_clip_px) {
                return false;
            }
        }
        true
    }
    /// Maps recorded loop-step slot indices into composited `RuntimeCore::instances` indices for
    /// both base-stream slots and stationary `CompositingMode::Direct` retained-layer slots
    /// (including `Slide` windows whose instances lie cleanly inside a stationary `Direct` capture).
    ///
    /// Slots inside translated, isolated, animated, or outer-layer-wrapped retained layers (or
    /// `Slide` windows whose clip/bounds interact with `outer_clip_px`) fail closed by setting
    /// `retained_conflict = true`.
    fn apply_retained_cycle_shifts(
        &mut self,
        bridge: &crate::present::PresentBridge,
        frame: &crate::present::PresentedFrame,
    ) {
        // Never return early when `bridge.shifts.entries` is empty while `bridge.contents` is
        // non-empty: an invisible/clipped-out retained layer still drained its captured cycle slots
        // and must mark `retained_conflict = true` so `loop_step` cannot patch unrelated base slots.
        if (bridge.contents.is_empty() && bridge.shifts.entries.is_empty())
            || self.paint.keep.get().is_none_or(|k| !k.cycles.has_any_retained_slot())
        {
            return;
        }
        // Per-content stationary Direct mapping: `Some((z_slot, comp_start, inst_len, outer_clip))`
        // only when the layer actually spliced a non-empty 1:1 visible slice into `composited`.
        let cap_meta: rune_core::SmallBuf<(Option<usize>, bool, Option<(usize, usize, usize, [f32; 4])>), 4> = bridge
            .contents
            .iter()
            .enumerate()
            .map(|(content_idx, content)| {
                let root_idx = self.tree.node_index.get(&content.root_node).copied();
                let fixed_box = content.painted_coverage.fixed_viewport_box;
                let direct_start = frame.layer(content.layer_id).and_then(|sample| {
                    if sample.compositing != crate::present::CompositingMode::Direct
                        || !sample.is_visible()
                        || sample.has_active_motion
                    {
                        return None;
                    }
                    let (dx, dy) =
                        crate::present::sample_translation_px(sample, content, frame.dpi_scale);
                    if dx != 0.0 || dy != 0.0 {
                        return None;
                    }
                    let outer_clip_px = rune_present::composite::sample_outer_clip_px(
                        sample,
                        frame.viewport,
                        frame.dpi_scale,
                    )?;
                    let comp_start =
                        bridge.composited_offset_for_capture(content.z_slot, content_idx);
                    let comp_end =
                        bridge.composited_offset_for_capture(content.z_slot, content_idx + 1);
                    let len = content.instances.len();
                    let inserted = comp_end.saturating_sub(comp_start);
                    (len > 0
                        && inserted == len
                        && bridge.shifts.base_index_for(comp_start).is_none())
                    .then_some((content.z_slot, comp_start, len, outer_clip_px))
                });
                (root_idx, fixed_box, direct_start)
            })
            .collect();

        let owner_capture = |node_idx: usize| -> Option<usize> {
            let mut cur = Some(node_idx);
            while let Some(idx) = cur {
                for (ci, &(root_idx, fixed_box, _)) in cap_meta.iter().enumerate() {
                    if root_idx == Some(idx) {
                        // A fixed viewport box paints its own root box in the non-posed base
                        // prefix; only strict descendants belong to the captured slice.
                        return (!fixed_box || node_idx != idx).then_some(ci);
                    }
                }
                cur = self.tree.get_node(idx).and_then(|n| n.parent());
            }
            None
        };

        let shifts = &bridge.shifts;
        let map_for = |node_idx: usize, idx: &mut usize| -> bool {
            match owner_capture(node_idx) {
                None => {
                    *idx = shifts.offset_for(*idx as u32) as usize;
                    true
                }
                Some(ci) => {
                    let Some((z_slot, comp_start, len, _)) = cap_meta[ci].2 else {
                        return false;
                    };
                    let Some(local) = idx.checked_sub(z_slot) else {
                        return false;
                    };
                    if local >= len {
                        return false;
                    }
                    *idx = comp_start + local;
                    true
                }
            }
        };

        let instances = &self.instances;
        let cycles = &mut self.paint.keep.or_insert().cycles;
        let mut ok = true;
        for s in &mut cycles.slots {
            ok &= CyclePaint::map_slot_kind(&mut s.kind, |at| map_for(s.node, at));
        }
        for s in &mut cycles.sequences {
            ok &= CyclePaint::map_slot_kind(&mut s.kind, |at| map_for(s.node, at));
        }
        for s in &mut cycles.dot_cycles {
            ok &= map_for(s.node, &mut s.first_inst);
        }
        for r in &mut cycles.rotations {
            // Rotating glyphs change their swept `quad_bounds()` each tick, which could cross
            // `outer_clip_px` after `composite/clip.rs` evaluated the capture-time quad shortcut.
            if owner_capture(r.node).is_some() {
                ok = false;
                break;
            }
            ok &= map_for(r.node, &mut r.at);
        }
        for ic in &mut cycles.icons {
            let Some(&node_idx) = self.tree.node_index.get(&ic.node_id) else {
                ok = false;
                break;
            };
            ok &= map_for(node_idx, &mut ic.at);
        }
        for ts in &mut cycles.track_slots {
            ok &= CyclePaint::map_slot_kind(&mut ts.kind, |at| map_for(ts.node, at));
        }
        for fs in &mut cycles.fill_slots {
            if owner_capture(fs.node).is_some() {
                ok = false;
                break;
            }
            ok &= map_for(fs.node, &mut fs.at);
        }
        if let Some(cp) = cycles.caret_pulse.as_mut() {
            for (at, _) in &mut cp.rects {
                ok &= map_for(cp.node, at);
            }
        }
        for sl in &mut cycles.slides {
            let has_nested_capture = cap_meta
                .iter()
                .any(|&(root_idx, _, _)| root_idx.is_some_and(|r| r > sl.window && r < sl.end));
            if has_nested_capture {
                ok = false;
                break;
            }
            match owner_capture(sl.window) {
                None => {
                    let len = sl.instances.end.saturating_sub(sl.instances.start);
                    if !shifts.range_is_contiguous(sl.instances.start, sl.instances.end) {
                        ok = false;
                        break;
                    }
                    let new_start = shifts.offset_for(sl.instances.start as u32) as usize;
                    sl.instances = new_start..new_start + len;
                }
                Some(ci) => {
                    let Some((z_slot, comp_start, len, outer_clip_px)) = cap_meta[ci].2 else {
                        ok = false;
                        break;
                    };
                    let (Some(local_start), Some(local_end)) = (
                        sl.instances.start.checked_sub(z_slot),
                        sl.instances.end.checked_sub(z_slot),
                    ) else {
                        ok = false;
                        break;
                    };
                    if local_start > local_end || local_end > len {
                        ok = false;
                        break;
                    }
                    let new_start = comp_start + local_start;
                    let new_end = comp_start + local_end;
                    let (Some(raw_slice), Some(comp_slice)) = (
                        bridge.contents[ci].instances.get(local_start..local_end),
                        instances.get(new_start..new_end),
                    ) else {
                        ok = false;
                        break;
                    };
                    if !retained_slide_slice_safe(sl, raw_slice, comp_slice, outer_clip_px) {
                        ok = false;
                        break;
                    }
                    sl.instances = new_start..new_end;
                }
            }
        }
        let has_retained_overlays =
            bridge.contents.iter().any(|c| !c.overlay_local_rects.is_empty());
        for sl in &mut cycles.offsets {
            let has_nested_capture = cap_meta
                .iter()
                .any(|&(root_idx, _, _)| root_idx.is_some_and(|r| r > sl.node && r < sl.end));
            if has_nested_capture
                || owner_capture(sl.node).is_some()
                || (has_retained_overlays && sl.has_overlay_hits())
                || !shifts.range_is_contiguous(sl.inst.start, sl.inst.end)
            {
                ok = false;
                break;
            }
            let old_start = sl.inst.start;
            let len = sl.inst.end.saturating_sub(old_start);
            let new_start = shifts.offset_for(old_start as u32) as usize;
            sl.inst = new_start..new_start + len;
            sl.rebase_check(old_start, new_start);
        }
        if !ok {
            cycles.retained_conflict = true;
        }
    }

    /// Mirrors in-place `loop_step` mutations at `patched` back into `bridge.base_instances` and
    /// stationary `Direct` `bridge.contents[*].instances` (preserving normalized outer clips/fades
    /// for body-patched slots, mirroring `Counter` `Slide` clip/fade updates, and updating content
    /// hashes), returning `false` if any index cannot be safely mirrored.
    fn sync_retained_loop_patches(
        bridge: &mut crate::present::PresentBridge,
        composited: &[Instance],
        patched: &[u32],
    ) -> bool {
        if !bridge.has_base_stream() || patched.is_empty() {
            return true;
        }
        let any_retained = patched
            .iter()
            .any(|&c| bridge.shifts.base_index_for(c as usize).is_none());
        if !any_retained {
            return bridge.sync_base_instances_from_composited(composited, patched);
        }
        let Some(frame) = bridge.latest_frame() else {
            bridge.clear_base_stream();
            return false;
        };
        let mut dirty_contents: rune_core::SmallBuf<bool, 4> =
            core::iter::repeat_n(false, bridge.contents.len()).collect();
        let ranges: rune_core::SmallBuf<Option<(usize, usize, [f32; 4])>, 4> = bridge
            .contents
            .iter()
            .enumerate()
            .map(|(ci, content)| {
                let sample = frame.layer(content.layer_id)?;
                if sample.compositing != crate::present::CompositingMode::Direct
                    || !sample.is_visible()
                    || sample.has_active_motion
                {
                    return None;
                }
                let (dx, dy) =
                    crate::present::sample_translation_px(sample, content, frame.dpi_scale);
                if dx != 0.0 || dy != 0.0 {
                    return None;
                }
                let outer_clip_px = rune_present::composite::sample_outer_clip_px(
                    sample,
                    frame.viewport,
                    frame.dpi_scale,
                )?;
                let comp_start = bridge.composited_offset_for_capture(content.z_slot, ci);
                let comp_end = bridge.composited_offset_for_capture(content.z_slot, ci + 1);
                (comp_end.saturating_sub(comp_start) == content.instances.len())
                    .then_some((comp_start, comp_end, outer_clip_px))
            })
            .collect();

        let mut any_base_written = false;
        for &comp_idx in patched {
            let c = comp_idx as usize;
            let Some(&src) = composited.get(c) else {
                bridge.clear_base_stream();
                return false;
            };
            if let Some(b) = bridge.shifts.base_index_for(c) {
                let Some(dst) = bridge.base_instances.get_mut(b) else {
                    bridge.clear_base_stream();
                    return false;
                };
                *dst = src;
                any_base_written = true;
                continue;
            }
            let Some((ci, local, outer_clip_px)) = ranges.iter().enumerate().find_map(|(ci, r)| {
                let (lo, hi, outer_clip_px) = (*r)?;
                (c >= lo && c < hi).then_some((ci, c - lo, outer_clip_px))
            }) else {
                bridge.clear_base_stream();
                return false;
            };
            let insts = std::sync::Arc::make_mut(&mut bridge.contents[ci].instances);
            let Some(dst) = insts.get_mut(local) else {
                bridge.clear_base_stream();
                return false;
            };
            if inst_body_eq(&src, dst) {
                if !inst_clip_fade_eq(&src, dst) {
                    let mut reclipped = *dst;
                    let _ = rune_present::composite::clip_faded_instance_to_outer_rect(
                        &mut reclipped,
                        outer_clip_px,
                    );
                    if !inst_clip_fade_eq(&src, &reclipped) {
                        *dst = src;
                        dirty_contents[ci] = true;
                    }
                }
            } else {
                let saved_clip = dst.clip;
                let saved_fade = dst.fade;
                *dst = src;
                dst.clip = saved_clip;
                dst.fade = saved_fade;
                dirty_contents[ci] = true;
            }
        }
        let mut any_dirty = false;
        for (ci, dirty) in dirty_contents.into_iter().enumerate() {
            if dirty {
                any_dirty = true;
                let content = &mut bridge.contents[ci];
                content.content_hash = crate::present::hash_retained_content(
                    content.dpi_scale,
                    content.base_bounds,
                    content.base_clip,
                    content.base_scroll_offset,
                    &content.instances,
                    content.stationary_spans(),
                    content.scroll_fade.as_ref(),
                );
                content.glyph_pages_mask = crate::present::glyph_pages_mask(&content.instances);
            }
        }
        if any_dirty {
            bridge.refresh_glyph_pages();
            if bridge.pose_state().armed_or_pending().is_some() {
                let _ = bridge.invalidate_pose(
                    crate::present::PoseRejectReason::UnrelatedDirtyOrCommit,
                    None,
                    rune_motion::Vec2::ZERO,
                );
            }
        } else if any_base_written {
            bridge.invalidate_base_fingerprint();
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleStepRetainedCoreExt {
    fn close_retained_capture_slide(&mut self, cap: &crate::present::OpenRetainedCapture);
    fn retained_slides_pose_valid(&self) -> bool;
    fn apply_retained_cycle_shifts(&mut self, bridge: &crate::present::PresentBridge, frame: &crate::present::PresentedFrame);
    fn sync_retained_loop_patches(bridge: &mut crate::present::PresentBridge, composited: &[Instance], patched: &[u32]) -> bool;
}
