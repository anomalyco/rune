//! Stationary in-place splice-back and late-certification retry orchestration for eligible
//! retained scrollports that fail post-paint scroll-chrome certification (`dx_px == 0 && dy_px == 0`).

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::sync::Arc;

use rune_motion::Vec2;
use rune_paint::{Instance, Kind};

use crate::present::{
    CapturedLayer, ClipProvenance, FallbackReason, LayerTraits, PresentRect, RetainedLayerId,
    intersect_instance_clip,
};
use crate::runtime::RuntimeCore;

use super::super::fallback::fresh_paint::repack_fade_for_clip;
use super::super::passthrough::IDENTITY_FALLBACK_POSE;

/// Pre-commit check run inside `take_retained_fallback_retry` (after all nodes and sibling
/// scrollbars have painted on the first pass): if a stationary idle scrollport fails post-paint
/// scroll-chrome certification, splices it back in place when it is the sole `Eligible` capture
/// (allowing inline `Fallback` siblings) with identity pose and shift-safe side tables; otherwise
/// requests a clean same-frame ordinary
/// paint retry (`keep_reset_retry`).
pub(super) fn request_retry_for_uncertified_scroll_chrome(rt: &mut RuntimeCore) {
    if rt.paint.is_snapshot() {
        return;
    }
    let n_captures = rt
        .paint
        .present
        .as_deref()
        .map_or(0, |p| p.frame_captures.len());
    let mut retry_entries = Vec::new();
    for idx in 0..n_captures {
        let Some((layer_id, root_node, base_scroll, half_span)) =
            rt.paint.present.as_deref().and_then(|p| {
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
        let Some(&vp_idx) = rt.tree.node_index.get(&root_node) else {
            continue;
        };
        let Some(driver) = rt.tree.nodes[vp_idx]
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.clone())
        else {
            continue;
        };
        let certified = rt.paint.present.as_deref().and_then(|bridge| {
            match bridge.frame_captures.get(idx)? {
                CapturedLayer::Eligible { content, .. } => rt.try_build_armed_scroll_chrome(
                    vp_idx,
                    driver.as_ref(),
                    content,
                    &bridge.chrome_paint_spans,
                ),
                CapturedLayer::Fallback { .. } => None,
            }
        });
        if certified.is_none() {
            let memo_key = rt.scroll_chrome_memo_key(vp_idx);
            retry_entries.push((idx, vp_idx, layer_id, base_scroll, half_span, memo_key));
        }
    }
    if retry_entries.is_empty() {
        return;
    }
    for &(_, vp_idx, id, base_scroll, half_span, memo_key) in &retry_entries {
        let memo_env = rt.close_ineligible_memo_env(vp_idx);
        let memo_digest = rt.close_ineligible_memo_digest(vp_idx);
        rt.record_close_ineligible_memo(
            id,
            base_scroll,
            half_span,
            LayerTraits::SUPPORTED_2D,
            FallbackReason::StickyOverlap,
        );
        super::super::fallback::traits::set_close_ineligible_memo_flags(rt, id, vp_idx);
        rt.record_close_memo_digest(id, memo_env, memo_digest);
        rt.record_chrome_memo_key(id, memo_key);
    }
    if let [(splice_idx, _, _, _, _, _)] = retry_entries.as_slice()
        && try_splice_uncertified_scroll_chrome(rt, *splice_idx)
    {
        return;
    }
    if let Some(bridge) = rt.paint.present.as_deref_mut() {
        for (_, _, id, _, _, _) in retry_entries {
            if !bridge.fallback_fresh_ids.iter().any(|&(fid, _)| fid == id) {
                bridge
                    .fallback_fresh_ids
                    .push((id, FallbackReason::StickyOverlap));
            }
        }
        bridge.retry_fallback_build = true;
    }
}

/// Splices the sole `Eligible` stationary scrollport capture at `idx` (allowing sibling inline
/// `CapturedLayer::Fallback` entries) back into `rt.instances`, `rt.marks`, and `rt.hit` (clipped
/// to its rounded outer clip), shifts post-`z_slot` instance-indexed side tables, and converts it
/// into a `CapturedLayer::Fallback` with `IDENTITY_FALLBACK_POSE`, returning `true` when handled
/// without requesting a `keep_reset_retry()` second paint pass.
#[cold]
#[inline(never)]
fn try_splice_uncertified_scroll_chrome(rt: &mut RuntimeCore, idx: usize) -> bool {
    let s = rt.env.scale;
    if !(s.is_finite() && s > 0.0) || !rt.paint.host_dot_cycles.is_empty() || !rt.paint.host_carets.is_empty() {
        return false;
    }
    let vp = PresentRect::new(0.0, 0.0, rt.viewport.0, rt.viewport.1);
    let Some(eff_clip) = rt.paint.present.as_deref().and_then(|bridge| {
        // Sibling `CapturedLayer::Fallback` entries are already painted inline with no `z_slot` or
        // hit-slot offsets, so only reject when another `Eligible` capture is present.
        let has_other_eligible = bridge
            .frame_captures
            .iter()
            .enumerate()
            .any(|(j, c)| j != idx && matches!(c, CapturedLayer::Eligible { .. }));
        if bridge.retry_fallback_build || has_other_eligible {
            return None;
        }
        let CapturedLayer::Eligible { spec, content } = bridge.frame_captures.get(idx)? else {
            return None;
        };
        let &vp_idx = rt.tree.node_index.get(&content.root_node)?;
        let fp = bridge.fallback_pose_for(spec);
        let stationary = content.painted_coverage.fixed_viewport_box
            && spec.scroll.is_some()
            && spec.scroll_impulse.is_none()
            && spec.translation == Vec2::ZERO
            && spec.translation_spring.is_none()
            && (spec.opacity - 1.0).abs() <= 1e-4
            && spec.opacity_spring.is_none()
            && !spec.force_isolated
            && fp.translation == Vec2::ZERO
            && (fp.opacity - 1.0).abs() <= 1e-4
            && !fp.force_isolated
            && !fp.has_active_motion
            && content.dpi_scale.to_bits() == s.to_bits()
            && !content.painted_coverage.has_inner_layers_or_effects
            && content.painted_coverage.enclosing_layer_depth == 0
            && content.painted_coverage.clip_provenance == ClipProvenance::ProvenFixedRect
            && content.scroll_fade.is_none();
        if !stationary {
            return None;
        }
        let z_slot = content.z_slot;
        if z_slot > rt.instances.len()
            || content.hit_slot > rt.hit.hits.len()
            || content.wheel_slot > rt.hit.wheel_hits.len()
            || content.help_slot > rt.hit.help_hits.len()
            || content.drop_slot > rt.hit.drop_hits.len()
            || content.overlay_slot > rt.hit.overlay_hits.len()
        {
            return None;
        }
        let marks_ok = if rt.track_marks {
            rt.marks.len() == rt.instances.len()
                && content
                    .marks
                    .as_ref()
                    .is_some_and(|m| m.len() == content.instances.len())
        } else {
            content.marks.is_none() && rt.marks.is_empty()
        };
        if !marks_ok {
            return None;
        }
        let mut vp_end_cache = None;
        let mut get_vp_end = || *vp_end_cache.get_or_insert_with(|| rt.tree.subtree_end(vp_idx));
        // `VersionedShapeSlot` stores instance offsets relative to `PaintRec::inst_start`, and
        // splicing disables `PaintKeep::recording` below (`keep_end` clears `recs`), so only
        // reject versioned shapes inside the spliced subtree itself. `icon_aprons` stores
        // atlas UV keys (`apron_key`), not instance indices, and stays valid across splices.
        if rt.tree.has_versioned_shapes() {
            let vp_end = get_vp_end();
            if rt
                .tree
                .versioned_shape_nodes
                .iter()
                .any(|&s_idx| s_idx >= vp_idx && s_idx <= vp_end)
            {
                return None;
            }
        }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if !rt.paint.ca_dot_candidates.is_empty() || !rt.paint.ca_caret_candidates.is_empty() {
            let vp_end = get_vp_end();
            let blocks = |node: usize, slot: usize, after: usize| {
                (node > vp_idx && node <= vp_end)
                    || (slot == 0 && after > z_slot)
                    || (slot == 1 && after < z_slot)
                    || slot > 1
            };
            if rt.paint.ca_dot_candidates.iter().any(|c| blocks(c.node, c.retained_slot, c.after_instance))
                || rt.paint.ca_caret_candidates.iter().any(|c| blocks(c.node, c.retained_slot, c.after_instance))
            {
                return None;
            }
        }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        if !rt.paint.ca_dot_candidates.is_empty() || !rt.paint.ca_caret_candidates.is_empty() {
            return None;
        }
        let eff_clip = content
            .base_bounds
            .intersect(content.base_clip)
            .and_then(|r| r.intersect(vp))
            .and_then(|clipped| {
                let px = [
                    (clipped.x * s).round(),
                    (clipped.y * s).round(),
                    (clipped.right() * s).round(),
                    (clipped.bottom() * s).round(),
                ];
                (px[2] > px[0] && px[3] > px[1]).then_some(px)
            });
        let spliced_len = if eff_clip.is_some() {
            content.instances.len()
        } else {
            0
        };
        if spliced_len > 0 {
            if rt
                .instances
                .len()
                .checked_add(spliced_len)
                .is_none_or(|n| n > u32::MAX as usize)
            {
                return None;
            }
            let z_u32 = z_slot as u32;
            #[cfg(feature = "media")]
            if content.surface_slot > rt.surfaces.len()
                || rt.surfaces[content.surface_slot..]
                    .iter()
                    .any(|sf| (sf.before_instance as usize) < z_slot)
            {
                return None;
            }
            #[cfg(not(feature = "media"))]
            if !rt.surfaces.is_empty() {
                return None;
            }
            let sfb_straddles = rt.paint.layer_scroll_fade_blurs.iter().any(|sfb| {
                sfb.exempt_ranges
                    .iter()
                    .any(|r| r.start < r.end && r.start < z_u32 && r.end > z_u32)
            });
            if sfb_straddles {
                return None;
            }
        }
        let insts_ok = match eff_clip {
            Some(eff_clip_px) => content.instances.iter().all(|inst| {
                if matches!(
                    inst.kind(),
                    Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
                ) {
                    return false;
                }
                if inst.fade == [0; 4] {
                    return true;
                }
                let next_clip = intersect_instance_clip(inst.clip, eff_clip_px);
                if next_clip == inst.clip {
                    return true;
                }
                let mut probe = *inst;
                repack_fade_for_clip(&mut probe, inst.clip, next_clip, [0.0; 4], [0.0; 4])
            }),
            None => true,
        };
        let help_ok = content
            .help_targets
            .iter()
            .all(|&(_, _, local_seq, _)| local_seq <= content.targets.len());
        (insts_ok && help_ok).then_some(eff_clip)
    }) else {
        return false;
    };

    let content = {
        let Some(bridge) = rt.paint.present.as_deref_mut() else {
            return false;
        };
        let Some(slot) = bridge.frame_captures.get_mut(idx) else {
            return false;
        };
        let prev = std::mem::replace(
            slot,
            CapturedLayer::Fallback {
                id: RetainedLayerId(0),
                traits: LayerTraits::SUPPORTED_2D,
                reason: FallbackReason::StickyOverlap,
                pose: IDENTITY_FALLBACK_POSE,
                duplicate_id: false,
            },
        );
        let CapturedLayer::Eligible { content, .. } = prev else {
            return false;
        };
        if let CapturedLayer::Fallback { id, .. } = slot {
            *id = content.layer_id;
        }
        bridge.drained_z_slots.clear();
        bridge.chrome_paint_spans.clear();
        content
    };

    let mut inserted_insts = 0usize;
    if let Some(eff_clip_px) = eff_clip {
        let eff_clip_pt = [
            eff_clip_px[0] / s,
            eff_clip_px[1] / s,
            eff_clip_px[2] / s,
            eff_clip_px[3] / s,
        ];
        let z_slot = content.z_slot;
        let spliced_len = content.instances.len();
        inserted_insts = spliced_len;
        if spliced_len > 0 {
            let clip_inst = |inst: &mut Instance| {
                let prev_clip = inst.clip;
                let next_clip = intersect_instance_clip(prev_clip, eff_clip_px);
                if next_clip != prev_clip {
                    if inst.fade != [0; 4]
                        && !repack_fade_for_clip(inst, prev_clip, next_clip, [0.0; 4], [0.0; 4])
                    {
                        debug_assert!(
                            false,
                            "validated fade repack failed during scroll-chrome splice"
                        );
                    }
                    inst.clip = next_clip;
                }
            };
            let spliced_insts = match Arc::try_unwrap(content.instances) {
                Ok(mut v) => {
                    for inst in &mut v {
                        clip_inst(inst);
                    }
                    v
                }
                Err(arc) => arc
                    .iter()
                    .map(|&raw| {
                        let mut inst = raw;
                        clip_inst(&mut inst);
                        inst
                    })
                    .collect(),
            };
            rt.instances.splice(z_slot..z_slot, spliced_insts);
            if rt.track_marks
                && let Some(marks) = content.marks
            {
                match Arc::try_unwrap(marks) {
                    Ok(v) => {
                        rt.marks.splice(z_slot..z_slot, v);
                    }
                    Err(arc) => {
                        rt.marks.splice(z_slot..z_slot, arc.iter().copied());
                    }
                }
            }
            let z_u32 = z_slot as u32;
            let delta_u32 = spliced_len as u32;
            #[cfg(feature = "media")]
            for sf in &mut rt.surfaces[content.surface_slot..] {
                if sf.before_instance >= z_u32 {
                    sf.before_instance = sf.before_instance.saturating_add(delta_u32);
                }
            }
            for es in &mut rt.paint.element_shaders {
                if es.layer_instance >= z_u32 {
                    es.layer_instance = es.layer_instance.saturating_add(delta_u32);
                }
            }
            for lm in &mut rt.paint.layer_masks {
                if lm.layer_instance >= z_u32 {
                    lm.layer_instance = lm.layer_instance.saturating_add(delta_u32);
                }
            }
            for mb in &mut rt.paint.layer_motion_blurs {
                if mb.layer_instance >= z_u32 {
                    mb.layer_instance = mb.layer_instance.saturating_add(delta_u32);
                }
            }
            for ds in &mut rt.paint.layer_drop_shadows {
                ds.shift_instances_from(z_u32, delta_u32);
            }
            for sfb in &mut rt.paint.layer_scroll_fade_blurs {
                let prev_hash = sfb.state_hash;
                let shifted = sfb.layer_instance >= z_u32;
                sfb.shift_instances_from(z_u32, delta_u32);
                if (shifted || sfb.state_hash != prev_hash)
                    && let Some(m) = rt.instances.get_mut(sfb.layer_instance as usize)
                {
                    m.uv = crate::render::pack_u64_f32(sfb.state_hash);
                }
            }
            for bf in &mut rt.paint.backdrop_filters {
                if bf.instance >= z_u32 {
                    bf.instance = bf.instance.saturating_add(delta_u32);
                }
            }
            for eb in &mut rt.paint.effect_backdrops {
                if eb.at >= z_u32 {
                    eb.at = eb.at.saturating_add(delta_u32);
                }
            }
            rt.paint
                .shift_selection_rect_indices_from(z_slot, spliced_len);
        }

        let (stat_x, stat_y) = (content.base_bounds.x, content.base_bounds.y);
        let ox = stat_x - content.base_scroll_offset.x;
        let oy = stat_y - content.base_scroll_offset.y;
        let stat_targets = content.stationary_targets;
        let clip_hit = |r: PresentRect, stationary: bool| -> Option<[f32; 4]> {
            let (bx, by) = if stationary { (stat_x, stat_y) } else { (ox, oy) };
            let x0 = (r.x + bx).max(eff_clip_pt[0]);
            let y0 = (r.y + by).max(eff_clip_pt[1]);
            let x1 = (r.right() + bx).min(eff_clip_pt[2]);
            let y1 = (r.bottom() + by).min(eff_clip_pt[3]);
            (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
        };

        let track_prefix = !content.help_targets.is_empty();
        let mut kept_prefix = if track_prefix {
            let mut p = Vec::with_capacity(content.targets.len() + 1);
            p.push(0usize);
            p
        } else {
            Vec::new()
        };
        let mut new_hits = Vec::with_capacity(content.targets.len());
        for t in content.targets {
            if let Some(r) = clip_hit(t.local_rect, t.stationary) {
                new_hits.push((t.node_id, r));
            }
            if track_prefix {
                kept_prefix.push(new_hits.len());
            }
        }
        let inserted_hits = new_hits.len();
        let hit_slot = content.hit_slot;
        rt.hit.hits.splice(hit_slot..hit_slot, new_hits);

        let new_wheel = content
            .wheel_targets
            .into_iter()
            .enumerate()
            .filter_map(|(i, (id, r))| {
                clip_hit(r, stat_targets.contains_wheel(i as u32)).map(|cr| (id, cr))
            });
        rt.hit
            .wheel_hits
            .splice(content.wheel_slot..content.wheel_slot, new_wheel);

        let new_overlay = content
            .overlay_local_rects
            .into_iter()
            .enumerate()
            .filter_map(|(i, r)| clip_hit(r, stat_targets.contains_overlay(i as u32)));
        rt.hit
            .overlay_hits
            .splice(content.overlay_slot..content.overlay_slot, new_overlay);

        if inserted_hits > 0 {
            for entry in &mut rt.hit.help_hits[content.help_slot..] {
                entry.2 = entry.2.saturating_add(inserted_hits);
            }
            for entry in &mut rt.hit.drop_hits[content.drop_slot..] {
                entry.2 = entry.2.saturating_add(inserted_hits);
            }
        }
        if track_prefix {
            let new_help = content
                .help_targets
                .into_iter()
                .enumerate()
                .filter_map(|(i, (id, r, local_seq, link))| {
                    clip_hit(r, stat_targets.contains_help(i as u32))
                        .map(|cr| (id, cr, hit_slot + kept_prefix[local_seq], link))
                });
            rt.hit
                .help_hits
                .splice(content.help_slot..content.help_slot, new_help);
        }
        rt.hit.abort_packed_recording();
        rt.hit.invalidate_grids();
    }

    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    for cand in &mut rt.paint.ca_dot_candidates {
        if cand.retained_slot > 0 {
            cand.after_instance = cand.after_instance.saturating_add(inserted_insts);
            cand.retained_slot = 0;
        }
    }
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    for cand in &mut rt.paint.ca_caret_candidates {
        if cand.retained_slot > 0 {
            cand.after_instance = cand.after_instance.saturating_add(inserted_insts);
            cand.retained_slot = 0;
        }
    }
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    let _ = inserted_insts;
    rt.clear_lazy_chrome_arm_slot();

    // Splicing invalidates post-`z_slot` `PaintKeep` ranges and cycle indices; disable recording
    // for this pass (`keep_end` clears `recs`) while leaving `close_ineligible` memo intact.
    let k = rt.paint.keep.or_insert();
    k.recording = false;
    k.retained.clear_cur();
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    {
        k.direct_fill_slots.clear();
        k.pending_direct_fill = None;
    }
    k.cycles.mark_retained_conflict();
    k.cycles.bump_paint();
    true
}
