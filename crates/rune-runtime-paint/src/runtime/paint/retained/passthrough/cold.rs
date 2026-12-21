//! Outlined `#[cold] #[inline(never)]` helpers for `retained::passthrough`:
//! memo-close environment and structural digests, stationary pass-through `PaintKeep` re-tagging,
//! virtual-list/chrome-reveal/sticky-clamped fallback probes, and unarmed-pose classification.

#![forbid(unsafe_code)]

use rune_motion::{NodeId, prop};
use rune_paint::Kind;
use rune_present::PoseNoArmedReason;

use crate::el::ClipAxes;
use crate::present::{CapturedLayer, PoseFastPathState, PresentBridge};
use crate::runtime::RuntimeCore;
use crate::runtime::motion::props::{P_BRIGHTNESS, P_ROTATE_X, P_ROTATE_Y, P_SCALE};
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::keep::{RANGE_DROP, RANGE_HELP, RANGE_HITS, RANGE_OVERLAY, RANGE_WHEEL};
use crate::runtime::paint::retained::{
    PaintRetainedCoreExt,
    chrome::fade::{PaintRetainedChromeFadeCoreExt, chrome_spec_shows},
    fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt,
    keep::{ACTIVE_CAPTURE_SLOT, BASE_CAPTURE_SLOT},
    virtual_window::{PaintRetainedVirtualWindowCoreExt, auto_pose::PaintRetainedVirtualWindowAutoPoseCoreExt},
    wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt,
};
use crate::runtime::rect::intersect;

use super::PaintRetainedPassthroughCoreExt;

pub(super) struct RetagArgs {
    pub(super) node_index: usize, pub(super) s: f32, pub(super) eff_clip_px: [f32; 4],
    pub(super) inst_len_before: usize, pub(super) hits_before: [usize; 5], pub(super) early_fallback_none: bool,
}

#[inline] fn fnv_mix(h: &mut u64, v: u64) { *h ^= v; *h = h.wrapping_mul(0x0000_0100_0000_01b3); }
#[inline] fn fnv_mix_f32(h: &mut u64, vals: &[f32]) { for &v in vals { fnv_mix(h, u64::from(v.to_bits())); } }

#[inline]
fn scroll_chrome_sibling_tag(key: Option<&str>) -> Option<u64> {
    match key {
        Some("scroll-bar") => Some(1),
        Some("scroll-bar-x") => Some(2),
        Some("arrow-start") => Some(3),
        Some("arrow-end") => Some(4),
        _ => None,
    }
}

#[cold] #[inline(never)]
pub(super) fn close_ineligible_memo_env(rt: &RuntimeCore, vp_idx: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let Some(vp_node) = rt.tree.nodes.get(vp_idx) else {
        return h;
    };
    fnv_mix(&mut h, u64::from(rt.env.scale.to_bits()));
    fnv_mix(&mut h, u64::from(rt.viewport.0.to_bits()));
    fnv_mix(&mut h, u64::from(rt.viewport.1.to_bits()));
    fnv_mix(&mut h, vp_node.id.0);
    fnv_mix(&mut h, u64::from(vp_node.epoch));
    fnv_mix_f32(&mut h, &rt.node_target(vp_idx));
    let has_lifted = rt.paint.has_lifted_anchors();
    let driver = vp_node
        .cold
        .get()
        .and_then(|c| c.rare.get())
        .and_then(|r| r.scroll_chrome.as_ref());
    let tree_flags = u64::from(rt.tree.has_sticky)
        | (u64::from(rt.tree.has_raise) << 1)
        | (u64::from(rt.tree.has_paint_order) << 2)
        | (u64::from(rt.tree.has_above) << 3)
        | (u64::from(rt.tree.has_portal) << 4)
        | (u64::from(has_lifted) << 5)
        | (u64::from(has_lifted && rt.paint.is_lifted_anchor(vp_idx)) << 6)
        | (u64::from(rt.host.blur_allowed()) << 7)
        | (u64::from(rt.host.backdrop_blur_allowed()) << 8)
        | (u64::from(driver.is_some()) << 9)
        | (u64::from(rt.subtree_exiting(vp_idx)) << 10);
    fnv_mix(&mut h, tree_flags);
    fnv_mix(&mut h, rt.motion.flying.len() as u64);
    // `sync_layer_paint_order` bumps `layer_order_gen` unconditionally when `clear` runs or
    // `has_above || has_portal` is set, so only mix it when lifted anchors, `paint_order`, or
    // active flights are present (flight count above also catches `handle_pruned_flights_cold`).
    if has_lifted || rt.tree.has_paint_order || !rt.motion.flying.is_empty() {
        fnv_mix(&mut h, rt.paint.layer_order_gen());
    }
    let mut anc = vp_node.parent();
    while let Some(a) = anc {
        let an = &rt.tree.nodes[a];
        fnv_mix(&mut h, an.id.0);
        fnv_mix_f32(&mut h, &rt.node_target(a));
        for v in [
            an.vis.opacity.to_bits(),
            an.vis.radius.to_bits(),
            rt.scene.get(an.id, prop::OPACITY).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, prop::BLUR).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, prop::PRESENCE).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, prop::PRESENCE_OPACITY).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, prop::SCALE).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, prop::ROTATION).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, P_SCALE).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, P_ROTATE_X).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, P_ROTATE_Y).map_or(u32::MAX, f32::to_bits),
            rt.scene.get(an.id, P_BRIGHTNESS).map_or(u32::MAX, f32::to_bits),
        ] {
            fnv_mix(&mut h, u64::from(v));
        }
        if let Some(mask) = rt.scene.get(an.id, prop::MASK) {
            fnv_mix(&mut h, 1);
            fnv_mix_f32(&mut h, &mask.0);
        } else {
            fnv_mix(&mut h, 0);
        }
        let clip_axes_tag = match an.clip_axes() {
            None => 0u64,
            Some(ClipAxes::Both) => 1,
            Some(ClipAxes::X) => 2,
            Some(ClipAxes::Y) => 3,
        };
        let mut aflags = u64::from(an.hidden())
            | (u64::from(an.vis_flags.raise()) << 1)
            | (u64::from(an.vis_flags.cache()) << 2)
            | (clip_axes_tag << 3)
            | (u64::from(has_lifted && rt.paint.is_lifted_anchor(a)) << 5)
            | (u64::from(rt.motion.has_retreating_shadows(an.id)) << 6)
            | (u64::from(rt.subtree_exiting(a)) << 7);
        if let Some(vc) = an.vis.cold.get() {
            aflags |= (u64::from(!vc.blend_mode.is_normal()) << 8)
                | (u64::from(!vc.cutouts.is_empty()) << 9)
                | (u64::from(vc.mask.is_some()) << 10)
                | (u64::from(vc.shader.is_some()) << 11)
                | (u64::from(vc.effect.is_some()) << 12)
                | (u64::from(an.vis.has_layer_affine()) << 13)
                | (u64::from(an.vis.has_3d_static()) << 14)
                | (u64::from(vc.clip_corners.is_some()) << 15)
                | (u64::from(vc.clip.is_some()) << 16)
                | (u64::from(vc.motion_blur.is_some()) << 17)
                | (u64::from(vc.clip_fade_while_moving) << 18)
                | (u64::from(vc.group_opacity.is_some()) << 19)
                | (u64::from(vc.color_matrix.is_some()) << 20)
                | (u64::from(vc.alpha_cast != 0) << 21)
                | (u64::from(vc.clip_in_scroll) << 22)
                | (u64::from(vc.clip_to_content) << 23)
                | (u64::from(vc.layer_filter.as_u8()) << 24)
                | (u64::from(vc.layer_mips) << 26);
            fnv_mix(&mut h, u64::from(vc.alpha_cast));
            for v in [
                vc.layer_opacity.to_bits(),
                vc.blur.to_bits(),
                vc.backdrop_blur.to_bits(),
                vc.brightness.to_bits(),
                vc.rotate.to_bits(),
                vc.slant.to_bits(),
                vc.clip_radius.map_or(u32::MAX, f32::to_bits),
            ] {
                fnv_mix(&mut h, u64::from(v));
            }
            if let Some(go) = vc.group_opacity {
                fnv_mix_f32(&mut h, &go);
            }
            if let Some(cm) = vc.color_matrix.as_deref() {
                fnv_mix_f32(&mut h, &cm.to_array());
            }
            if let Some(corners) = vc.clip_corners {
                fnv_mix_f32(&mut h, &corners);
            }
            if let Some(clip) = vc.clip {
                fnv_mix_f32(&mut h, &clip);
            }
        }
        fnv_mix(&mut h, aflags);
        anc = an.parent();
    }
    if let Some(driver) = driver {
        match driver.snapshot_vertical_native(rt.now_clock()) {
            Some(snap) => {
                let sp = &snap.spec;
                let sflags = 1u64
                    | (u64::from(snap.visible) << 1)
                    | (u64::from(snap.overlay) << 2)
                    | (u64::from(chrome_spec_shows(sp)) << 3)
                    | (u64::from(sp.gutter) << 4)
                    | (u64::from(sp.centered) << 5)
                    | (u64::from(sp.thumb_only) << 6)
                    | (u64::from(sp.rtl) << 7);
                fnv_mix(&mut h, sflags);
                // Exclude `max_scroll` when `chrome_spec_shows` is unchanged so streaming
                // appends do not churn the memo; hash all other layout-affecting spec fields.
                fnv_mix_f32(
                    &mut h,
                    &[
                        sp.viewport_size[0], sp.viewport_size[1], sp.strip_width, sp.thumb_width,
                        sp.widest_width, sp.edge_gap, sp.top_offset, sp.end_offset,
                        sp.inset, sp.min_thumb, sp.clear_border, sp.device_pixels,
                    ],
                );
            }
            None => fnv_mix(&mut h, 0),
        }
        if let Some(outer_idx) = vp_node.parent() {
            let ps = rt.paint.pixel_snap.or_init();
            let n_nodes = rt.tree.nodes.len();
            let mut vp_end_cache = None;
            let mut j = outer_idx + 1;
            while j < n_nodes && rt.tree.nodes[j].parent().is_some_and(|p| p >= outer_idx) {
                if j == vp_idx {
                    j = *vp_end_cache.get_or_insert_with(|| rt.retained_subtree_end_exclusive(vp_idx));
                    continue;
                }
                let node = &rt.tree.nodes[j];
                if node.parent() == Some(outer_idx)
                    && let Some(key_tag) = scroll_chrome_sibling_tag(node.key.as_deref())
                {
                    fnv_mix(&mut h, key_tag | (u64::from(j > vp_idx) << 3));
                    fnv_mix(&mut h, u64::from(rt.subtree_has_transient_layer_motion(j)));
                    let mut k = j;
                    while k < n_nodes && (k == j || rt.tree.nodes[k].parent().is_some_and(|p| p >= j)) {
                        let cn = &rt.tree.nodes[k];
                        let cflags = u64::from(has_lifted && rt.paint.is_lifted_anchor(k))
                            | (u64::from(cn.vis_flags.raise()) << 1)
                            | (u64::from(rt.subtree_exiting(k)) << 2)
                            | (u64::from(ps.node_gliding(cn.id)) << 3)
                            | (u64::from(i32::from(cn.vis.paint_order) as u32) << 8);
                        fnv_mix(&mut h, cn.id.0);
                        fnv_mix(&mut h, cflags);
                        k += 1;
                    }
                    j = k;
                } else {
                    j += 1;
                }
            }
        }
    }
    h
}

#[cold] #[inline(never)]
pub(super) fn close_ineligible_memo_digest(rt: &RuntimeCore, vp_idx: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let Some(vp_node) = rt.tree.nodes.get(vp_idx) else {
        return h;
    };
    fnv_mix(&mut h, rt.scrollport_scoped_digest(vp_idx, vp_idx));
    let has_lifted = rt.paint.has_lifted_anchors();
    let end = rt.tree.subtree_end(vp_idx);
    for off in 0..(end - vp_idx) {
        fnv_mix_f32(&mut h, &rt.node_target(vp_idx + 1 + off));
        if has_lifted && rt.paint.is_lifted_anchor(vp_idx + 1 + off) {
            fnv_mix(&mut h, off as u64);
        }
    }
    let has_scroll_chrome = vp_node
        .cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.scroll_chrome.is_some());
    if has_scroll_chrome && let Some(outer_idx) = vp_node.parent() {
        fnv_mix_f32(&mut h, &rt.node_target(outer_idx));
        let n_nodes = rt.tree.nodes.len();
        let mut j = outer_idx + 1;
        while j < n_nodes && rt.is_descendant_of(j, outer_idx) {
            if j == vp_idx {
                j = end + 1;
                continue;
            }
            let node = &rt.tree.nodes[j];
            if node.parent() == Some(outer_idx)
                && let Some(key_tag) = scroll_chrome_sibling_tag(node.key.as_deref())
            {
                fnv_mix(&mut h, key_tag | (u64::from(j > vp_idx) << 3));
                let mut k = j;
                while k < n_nodes && (k == j || rt.is_descendant_of(k, j)) {
                    let cn = &rt.tree.nodes[k];
                    fnv_mix(&mut h, cn.id.0);
                    fnv_mix(&mut h, u64::from(cn.epoch));
                    fnv_mix(&mut h, u64::from(has_lifted && rt.paint.is_lifted_anchor(k)));
                    fnv_mix_f32(&mut h, &rt.node_target(k));
                    k += 1;
                }
                j = k;
            } else {
                j += 1;
            }
        }
    }
    h
}

#[cold] #[inline(never)]
pub(super) fn retag_stationary_passthrough_keep(rt: &mut RuntimeCore, args: RetagArgs) {
    let RetagArgs { node_index, s, eff_clip_px, inst_len_before, hits_before, early_fallback_none } = args;
    let retry = rt.paint.present.as_deref().is_some_and(|b| b.retry_fallback_build);
    let intact = !retry
        && rt.instances.len() == inst_len_before
        && eff_clip_px[2] > eff_clip_px[0]
        && eff_clip_px[3] > eff_clip_px[1];
    let mut dropped_mask = 0u8;
    if rt.hit.hits.len() != hits_before[0] { dropped_mask |= RANGE_HITS | RANGE_HELP | RANGE_DROP; }
    if rt.hit.wheel_hits.len() != hits_before[1] { dropped_mask |= RANGE_WHEEL; }
    if rt.hit.overlay_hits.len() != hits_before[2] { dropped_mask |= RANGE_OVERLAY; }
    if rt.hit.help_hits.len() != hits_before[3] { dropped_mask |= RANGE_HELP; }
    if rt.hit.drop_hits.len() != hits_before[4] { dropped_mask |= RANGE_DROP; }
    let open_unpainted_start = rt.paint.keep.or_init().retained.open_unpainted_start;
    if rt.paint.keep.or_init().recording && !rt.paint.keep.or_init().in_lifted {
        let hi = rt.paint.keep.or_init().hi.min(rt.paint.keep.or_init().recs.len());
        if intact {
            let inh_hi = hi.min(rt.paint.inh_scratch.len());
            for k in node_index..inh_hi {
                let mut inh = rt.paint.inh_scratch[k];
                let (old_c, old_pc) = rt.paint.inh_clips_of(&inh);
                let new_c = intersect(old_c, eff_clip_px);
                let new_pc = intersect(old_pc, eff_clip_px);
                if new_c != old_c || new_pc != old_pc {
                    let parent_cid = rt.tree.nodes[k]
                        .parent()
                        .and_then(|p| rt.paint.inh_scratch.get(p))
                        .map_or(0, |ph| ph.clip_id);
                    rt.paint.set_inh_clips(&mut inh, parent_cid, new_c, new_pc);
                    rt.paint.inh_scratch[k] = inh;
                }
            }
        }
        if let Some(root_rec) = rt.paint.keep.or_insert().recs.get_mut(node_index) {
            root_rec.set_keep(false);
        }
        let start_node = node_index.saturating_add(1);
        if start_node < hi {
            let unpainted_start = open_unpainted_start
                .min(rt.paint.keep.or_init().retained.cur_unpainted.len());
            // Walk in reverse DFS post-order so child failures propagate upward to parents in
            // O(subtree) without reading `PaintRec::end` (which `keep_end` populates later).
            for j in (start_node..hi).rev() {
                let rec = rt.paint.keep.or_init().recs[j];
                if rec.capture_slot() != ACTIVE_CAPTURE_SLOT {
                    continue;
                }
                let rec_inst = rec.inst(&rt.paint.keep.or_init().rec_extras);
                let mut keep_ok = intact
                    && rec.keep()
                    && (rec.range_mask & dropped_mask) == 0
                    && rt.paint.seen.get(j).copied().unwrap_or(false)
                    && rec_inst[0] <= rec_inst[1]
                    && (rec_inst[1] as usize) <= rt.instances.len();
                if keep_ok {
                    let n = &rt.tree.nodes[j];
                    let has_dot = n.vis.cold.get().is_some_and(|vc| vc.dot_cycle.is_some());
                    if n.clip_axes().is_some()
                        || n.vis.clip_radius.is_some()
                        || n.vis.clip_corners.is_some()
                        || n.vis.clip.is_some()
                        || has_dot
                        || rt.paint.keep.or_init().retained.cur_unpainted[unpainted_start..]
                            .iter()
                            .any(|u| u.node as usize == j)
                    {
                        keep_ok = false;
                    } else if let Some(&[x, y, w, h]) = rt.paint.drawn.get(j) {
                        // `PaintState::drawn` stores `[x, y, width, height]` in points.
                        if !(w > 0.0
                            && h > 0.0
                            && x * s >= eff_clip_px[0]
                            && y * s >= eff_clip_px[1]
                            && (x + w) * s <= eff_clip_px[2]
                            && (y + h) * s <= eff_clip_px[3])
                        {
                            keep_ok = false;
                        }
                    } else {
                        keep_ok = false;
                    }
                }
                if keep_ok {
                    for q in &rt.instances[rec_inst[0] as usize..rec_inst[1] as usize] {
                        if matches!(
                            q.kind(),
                            Some(
                                Kind::Layer
                                    | Kind::LayerEnd
                                    | Kind::BackdropBlur
                                    | Kind::Effect
                                    | Kind::Triangle
                            )
                        ) || q.clip != eff_clip_px
                            || q.fade != [0; 4]
                            || !(q.rect[2] >= 0.0
                                && q.rect[3] >= 0.0
                                && q.rect[0] >= eff_clip_px[0]
                                && q.rect[1] >= eff_clip_px[1]
                                && q.rect[0] + q.rect[2] <= eff_clip_px[2]
                                && q.rect[1] + q.rect[3] <= eff_clip_px[3])
                        {
                            keep_ok = false;
                            break;
                        }
                    }
                }
                let slot_rec = &mut rt.paint.keep.or_insert().recs[j];
                slot_rec.set_capture_slot(BASE_CAPTURE_SLOT);
                slot_rec.set_keep(keep_ok);
                if !keep_ok
                    && let Some(p) = rt.tree.nodes[j].parent()
                    && p >= start_node
                {
                    rt.paint.keep.or_insert().recs[p].set_keep(false);
                }
            }
        }
    }
    let ret = &mut rt.paint.keep.or_insert().retained;
    if early_fallback_none {
        ret.cur_unpainted.truncate(ret.open_unpainted_start);
    }
    ret.open_unpainted_start = ret.cur_unpainted.len();
}

#[cold] #[inline(never)]
pub(super) fn passthrough_scrollport_virtual_filling(
    rt: &RuntimeCore,
    bridge: &PresentBridge,
) -> bool {
    for cap in &bridge.frame_captures {
        let CapturedLayer::Fallback { id, traits, .. } = cap else {
            continue;
        };
        if !traits.is_eligible() {
            continue;
        }
        for idx in 0..rt.tree.nodes.len() {
            if rt.node_retained_layer_id(idx) == Some(*id)
                && let Ok(Some((_, v))) = rt.structural_virtual_list_for_viewport(idx)
                && v.has_deferred_overscan_fill()
            {
                return true;
            }
        }
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn passthrough_scrollport_scroll_chrome_revealing(
    rt: &RuntimeCore,
    bridge: &PresentBridge,
) -> bool {
    let now = rt.now_clock();
    for cap in &bridge.frame_captures {
        let CapturedLayer::Fallback { id, traits, .. } = cap else {
            continue;
        };
        if !traits.is_eligible() {
            continue;
        }
        for (idx, node) in rt.tree.nodes.iter().enumerate() {
            if rt.node_retained_layer_id(idx) != Some(*id)
                || node.scroll.is_none()
                || node.hidden()
                || node.inert()
                || rt.subtree_exiting(idx)
                || node
                    .handlers
                    .get()
                    .is_some_and(|h| h.on_scroll_offset.is_some() || h.on_scroll_offset_tx.is_some())
            {
                continue;
            }
            let Some(driver) = node
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.scroll_chrome.as_ref())
            else {
                continue;
            };
            let Some(st) = rt.scroll.scrolls.get(&node.id) else {
                continue;
            };
            if st.slack.height().abs() > 1e-5 {
                continue;
            }
            if let Some(outer_idx) = node.parent() {
                let mut permanent_block = false;
                for j in (outer_idx + 1)..rt.tree.nodes.len() {
                    if !rt.is_descendant_of(j, outer_idx) {
                        break;
                    }
                    let key = rt.tree.nodes[j].key.as_deref();
                    if (rt.tree.nodes[j].parent() == Some(outer_idx)
                        && key == Some("scroll-bar-x"))
                        || matches!(key, Some("arrow-start" | "arrow-end"))
                    {
                        permanent_block = true;
                        break;
                    }
                }
                if permanent_block {
                    continue;
                }
            }
            let animating = rt.scroll_chrome_animating(idx);
            let scrolling = st.mode.wheel().is_some() || rt.scroll.wheel_active_phased(now);
            if !animating && !scrolling {
                continue;
            }
            match driver.snapshot_vertical_native(now) {
                Some(_) if animating => return true,
                Some(snap) if !snap.visible && snap.overlay && scrolling => {
                    let sp = &snap.spec;
                    let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
                    if sp.max_scroll[1].max(0.0) > 0.5 && len >= sp.min_thumb {
                        return true;
                    }
                }
                None if animating => return true,
                _ => {}
            }
        }
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn passthrough_scrollport_sticky_clamped(
    rt: &RuntimeCore,
    bridge: &PresentBridge,
) -> bool {
    if passthrough_scrollport_scroll_chrome_revealing(rt, bridge) {
        return true;
    }
    if !rt.tree.has_sticky {
        return false;
    }
    for cap in &bridge.frame_captures {
        let CapturedLayer::Fallback { id, traits, .. } = cap else {
            continue;
        };
        if !traits.is_eligible() {
            continue;
        }
        for (idx, node) in rt.tree.nodes.iter().enumerate() {
            if rt.node_retained_layer_id(idx) != Some(*id)
                || node.scroll.is_none()
                || !node.scroll_axes.y()
                || node.scroll_axes.x()
            {
                continue;
            }
            let Some(st) = rt.scroll.scrolls.get(&node.id) else { continue };
            let drawn_y = (!matches!(st.drawn, crate::runtime::PixelHold::Unseen)).then(|| st.drawn.y());
            for j in (idx + 1)..rt.tree.nodes.len() {
                if !rt.is_descendant_of(j, idx) {
                    break;
                }
                let dn = &rt.tree.nodes[j];
                if dn.sticky.is_none() || dn.hidden() {
                    continue;
                }
                if matches!(
                    rt.sticky_top_phase_for_node(idx, j, st.offset, drawn_y),
                    Ok(crate::runtime::scroll::sticky::StickyTopPhase::ClampedBoundary)
                ) {
                    return true;
                }
            }
        }
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn classify_unarmed_pose_subreason(
    rt: &RuntimeCore,
    viewport_id: NodeId,
    can_lazy_arm: bool,
) -> PoseNoArmedReason {
    let Some(bridge) = rt.paint.present.as_deref() else {
        return PoseNoArmedReason::NotCaptured;
    };
    if matches!(bridge.pose_state(), PoseFastPathState::Reconcile { .. }) {
        return PoseNoArmedReason::Reconciling;
    }
    if !bridge.has_active_layers() || bridge.contents.is_empty() {
        return PoseNoArmedReason::NotCaptured;
    }
    if can_lazy_arm {
        return PoseNoArmedReason::NotYetCommitted;
    }
    if bridge.consecutive_zero_pose_arms() >= PresentBridge::MAX_ZERO_YIELD_REARMS {
        return PoseNoArmedReason::Invalidated;
    }
    if !bridge.has_base_stream() {
        return PoseNoArmedReason::NoDirectSurface;
    }
    if rt.has_continuous_pose_blocker_for(Some(viewport_id)) {
        return PoseNoArmedReason::Disabled;
    }
    if !rt.viewport_allows_pose_only_scroll(viewport_id) {
        return PoseNoArmedReason::NotScrollable;
    }
    PoseNoArmedReason::Other
}
