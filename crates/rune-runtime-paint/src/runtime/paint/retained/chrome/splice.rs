//! Stationary in-place splice-back and late-certification retry orchestration for eligible
//! retained scrollports that fail post-paint scroll-chrome certification (`dx_px == 0 && dy_px == 0`).

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::sync::Arc;

use rune_motion::Vec2;
use rune_paint::Kind;

use crate::present::{
    CapturedLayer, ClipProvenance, FallbackReason, LayerTraits, PresentRect, RetainedLayerId,
    intersect_instance_clip,
};
use crate::runtime::RuntimeCore;

use super::super::passthrough::IDENTITY_FALLBACK_POSE;

/// Pre-commit check run inside `take_retained_fallback_retry` (after all nodes and sibling
/// scrollbars have painted on the first pass): if a stationary idle scrollport fails post-paint
/// scroll-chrome certification, splices it back in place when it is the sole eligible capture
/// with identity pose and clean side tables; otherwise requests a clean same-frame ordinary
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
            retry_entries.push((idx, layer_id, base_scroll, half_span, memo_key));
        }
    }
    if retry_entries.is_empty() {
        return;
    }
    for &(_, id, base_scroll, half_span, memo_key) in &retry_entries {
        rt.record_close_ineligible_memo(
            id,
            base_scroll,
            half_span,
            LayerTraits::SUPPORTED_2D,
            FallbackReason::StickyOverlap,
        );
        rt.record_chrome_memo_key(id, memo_key);
    }
    if let [(splice_idx, _, _, _, _)] = retry_entries.as_slice()
        && try_splice_uncertified_scroll_chrome(rt, *splice_idx)
    {
        return;
    }
    if let Some(bridge) = rt.paint.present.as_deref_mut() {
        for (_, id, _, _, _) in retry_entries {
            if !bridge.fallback_fresh_ids.iter().any(|&(fid, _)| fid == id) {
                bridge
                    .fallback_fresh_ids
                    .push((id, FallbackReason::StickyOverlap));
            }
        }
        bridge.retry_fallback_build = true;
    }
}

/// Splices the sole eligible stationary scrollport capture at `idx` back into `rt.instances`,
/// `rt.marks`, and `rt.hit` (clipped to its rounded outer clip) and converts it into a
/// `CapturedLayer::Fallback` with `IDENTITY_FALLBACK_POSE`, returning `true` when handled
/// without requesting a `keep_reset_retry()` second paint pass.
#[cold]
#[inline(never)]
fn try_splice_uncertified_scroll_chrome(rt: &mut RuntimeCore, idx: usize) -> bool {
    let s = rt.env.scale;
    if !(s.is_finite() && s > 0.0)
        || !rt.surfaces.is_empty()
        || !rt.paint.element_shaders.is_empty()
        || !rt.paint.layer_masks.is_empty()
        || !rt.paint.ca_dot_candidates.is_empty()
        || !rt.paint.icon_aprons.is_empty()
        || !rt.paint.selection_rect_indices.is_empty()
        || rt.paint.has_untracked_recomposite_effects()
        || rt.tree.has_versioned_shapes()
    {
        return false;
    }
    let can_splice = rt.paint.present.as_deref().is_some_and(|bridge| {
        if bridge.retry_fallback_build {
            return false;
        }
        let eligible_count = bridge
            .frame_captures
            .iter()
            .filter(|c| matches!(c, CapturedLayer::Eligible { .. }))
            .count();
        if eligible_count != 1 {
            return false;
        }
        let Some(CapturedLayer::Eligible { spec, content }) = bridge.frame_captures.get(idx)
        else {
            return false;
        };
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
            && content.painted_coverage.clip_provenance == ClipProvenance::ProvenFixedRect;
        if !stationary {
            return false;
        }
        if content.z_slot > rt.instances.len()
            || content.hit_slot > rt.hit.hits.len()
            || content.wheel_slot > rt.hit.wheel_hits.len()
            || content.help_slot > rt.hit.help_hits.len()
            || content.drop_slot > rt.hit.drop_hits.len()
            || content.overlay_slot > rt.hit.overlay_hits.len()
        {
            return false;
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
            return false;
        }
        let insts_ok = content.instances.iter().all(|inst| {
            !matches!(
                inst.kind(),
                Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
            ) && inst.fade == [0; 4]
        });
        let help_ok = content
            .help_targets
            .iter()
            .all(|&(_, _, local_seq, _)| local_seq <= content.targets.len());
        insts_ok && help_ok
    });
    if !can_splice {
        return false;
    }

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

    let vp = PresentRect::new(0.0, 0.0, rt.viewport.0, rt.viewport.1);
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

    if let Some(eff_clip_px) = eff_clip {
        let eff_clip_pt = [
            eff_clip_px[0] / s,
            eff_clip_px[1] / s,
            eff_clip_px[2] / s,
            eff_clip_px[3] / s,
        ];
        let z_slot = content.z_slot;
        let spliced_insts = match Arc::try_unwrap(content.instances) {
            Ok(mut v) => {
                for inst in &mut v {
                    inst.clip = intersect_instance_clip(inst.clip, eff_clip_px);
                }
                v
            }
            Err(arc) => arc
                .iter()
                .map(|&raw| {
                    let mut inst = raw;
                    inst.clip = intersect_instance_clip(inst.clip, eff_clip_px);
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

        let ox = content.base_bounds.x - content.base_scroll_offset.x;
        let oy = content.base_bounds.y - content.base_scroll_offset.y;
        let clip_hit = |r: PresentRect| -> Option<[f32; 4]> {
            let x0 = (r.x + ox).max(eff_clip_pt[0]);
            let y0 = (r.y + oy).max(eff_clip_pt[1]);
            let x1 = (r.right() + ox).min(eff_clip_pt[2]);
            let y1 = (r.bottom() + oy).min(eff_clip_pt[3]);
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
            if let Some(r) = clip_hit(t.local_rect) {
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
            .filter_map(|(id, r)| clip_hit(r).map(|cr| (id, cr)));
        rt.hit
            .wheel_hits
            .splice(content.wheel_slot..content.wheel_slot, new_wheel);

        let new_overlay = content.overlay_local_rects.into_iter().filter_map(clip_hit);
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
            let new_help =
                content
                    .help_targets
                    .into_iter()
                    .filter_map(|(id, r, local_seq, link)| {
                        clip_hit(r).map(|cr| (id, cr, hit_slot + kept_prefix[local_seq], link))
                    });
            rt.hit
                .help_hits
                .splice(content.help_slot..content.help_slot, new_help);
        }
        rt.hit.abort_packed_recording();
        rt.hit.invalidate_grids();
    }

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
