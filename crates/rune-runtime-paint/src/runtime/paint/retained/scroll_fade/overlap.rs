//! Drained retained-sibling backdrop hazard checks and unisolated scrolling sibling-overlap
//! certification for root 1D vertical `.scroll_fade(...)` on the `PoseOnly` fast path.
//!
//! Full paint isolates every visible descendant satisfying `check_soft_fade_isolate_cold`
//! (`build/layers/cold.rs:493-500`: `!defers_to_sticky && in_fade(...) && (paints >= 2 ||
//! (paints == 1 && has_child))`) into its own `Kind::Layer` so overlapping primitives inside that
//! card fade once as a group, matching our single-pass scrim algebraically
//! (`f * C + (1 - f * a_c) * B`). Transparent containers (`paints == 0`), containers deferring to
//! a vertical sticky descendant, or painted parents whose emitted bounds overflow their own rect
//! (so a child can enter a fade band while `in_fade` is `false` on the parent) do not reliably
//! isolate, so overlapping fade units inside them would bleed through each other in full paint;
//! this module collapses only self-contained candidates in `O(N)` and rejects overlaps (or sweeps
//! exceeding [`MAX_OVERLAP_PAIR_CHECKS`]) via a bounded `O(N log N)` vertical sweep.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use rune_core::SmallVec;
use rune_paint::NO_CLIP;

use super::{OVERLAP_EPS_PX, all_finite, rects_overlap, union_rect};
use crate::present::{
    CapturedLayer, OpenRetainedCapture, POSE_MAX_STATIONARY_SPANS, ScrollFadeCapture,
};
use crate::runtime::RuntimeCore;
use crate::runtime::motion::props::P_TEXT;
use crate::runtime::rect::intersect;
use crate::runtime::types::Node;

/// Returns `true` if an earlier `Eligible` retained capture drained from `self.instances` during
/// the current build sits above `base_instances[bg_idx]` (i.e. `bg_idx < z_slot <= inst_start`)
/// and can overlap the active device-pixel fade `band` when CPU composition reinserts it.
pub(super) fn has_overlapping_drained_retained_sibling(
    rt: &RuntimeCore,
    inst_start: usize,
    bg_idx: usize,
    band: [f32; 4],
    s: f32,
) -> bool {
    let Some(bridge) = rt.paint.present.as_deref() else {
        return false;
    };
    for cap in &bridge.frame_captures {
        let CapturedLayer::Eligible { content, .. } = cap else {
            continue;
        };
        if content.instances.is_empty() || content.z_slot > inst_start || content.z_slot <= bg_idx {
            continue;
        }
        if !content.dpi_scale.is_finite() || (content.dpi_scale - s).abs() > 1e-4 {
            return true;
        }
        let rect = if content.painted_coverage.fixed_viewport_box {
            let Some(r) = content.base_bounds.intersect(content.base_clip) else {
                continue;
            };
            r
        } else {
            content.base_clip
        };
        let bounds_px = [
            (rect.x * s).floor(),
            (rect.y * s).floor(),
            (rect.right() * s).ceil(),
            (rect.bottom() * s).ceil(),
        ];
        if !all_finite(bounds_px) || rects_overlap(bounds_px, band) {
            return true;
        }
    }
    false
}

fn is_transparent_only_text(rt: &RuntimeCore, dn: &Node) -> bool {
    dn.input.is_none()
        && dn.text_spec().is_some_and(|t| {
            t.color.a <= 0.0
                && t.spans.is_empty()
                && !t.has_glyph_effects()
                && !rt.scene.store().is_animating(dn.id, P_TEXT)
                && rt.scene.get(dn.id, P_TEXT).is_none_or(|c| c.a <= 0.0)
        })
}

fn node_paint_bounds_px(rt: &RuntimeCore, j: usize, s: f32) -> Result<Option<[f32; 4]>, ()> {
    let d = rt.paint.drawn.get(j).copied().ok_or(())?;
    if !all_finite(d) {
        return Err(());
    }
    let dn = &rt.tree.nodes[j];
    let (mut l, mut t, mut r, mut b) = (d[0], d[1], d[0] + d[2].max(0.0), d[1] + d[3].max(0.0));
    if dn.vis.slant != 0.0 {
        if !dn.vis.slant.is_finite() {
            return Err(());
        }
        let sx = d[3].max(0.0) * dn.vis.slant.abs();
        l -= sx;
        r += sx;
    }
    for sh in dn.vis.shadows.iter() {
        if sh.inset || sh.color.a <= 0.0 {
            continue;
        }
        if !sh.x.is_finite()
            || !sh.y.is_finite()
            || !sh.blur.is_finite()
            || !sh.spread.is_finite()
        {
            return Err(());
        }
        let reach = 3.0 * sh.blur.max(0.0) + sh.spread.max(0.0) + 1.0;
        l = l.min(d[0] + sh.x - reach);
        t = t.min(d[1] + sh.y - reach);
        r = r.max(d[0] + d[2].max(0.0) + sh.x + reach);
        b = b.max(d[1] + d[3].max(0.0) + sh.y + reach);
    }
    if let Some(ol) = dn.vis.outline
        && ol.width > 0.0
    {
        if !ol.width.is_finite() || !ol.offset.is_finite() {
            return Err(());
        }
        let reach = ol.width + ol.offset.max(0.0) + 1.0;
        l -= reach;
        t -= reach;
        r += reach;
        b += reach;
    }
    let out = [l * s, t * s, r * s, b * s];
    if !all_finite(out) {
        return Err(());
    }
    Ok((out[2] > out[0] && out[3] > out[1]).then_some(out))
}

/// Upper bound on active-pair comparisons in the vertical overlap sweep so wide horizontally
/// disjoint sets stay strictly `O(N log N)` on capture close, failing closed once exceeded.
const MAX_OVERLAP_PAIR_CHECKS: usize = 4096;
const INLINE_OVERLAP_UNITS: usize = 32;
const INLINE_OVERLAP_CLIPS: usize = 8;
const INLINE_ISO_FRAMES: usize = 8;

fn node_box_px(rt: &RuntimeCore, j: usize, s: f32) -> Result<[f32; 4], ()> {
    let d = rt.paint.drawn.get(j).copied().ok_or(())?;
    if !all_finite(d) {
        return Err(());
    }
    let box_px = [
        d[0] * s,
        d[1] * s,
        (d[0] + d[2].max(0.0)) * s,
        (d[1] + d[3].max(0.0)) * s,
    ];
    all_finite(box_px).then_some(box_px).ok_or(())
}

fn node_child_clip_px(
    rt: &RuntimeCore,
    j: usize,
    cur_clip: [f32; 4],
    s: f32,
) -> Result<Option<[f32; 4]>, ()> {
    let dn = &rt.tree.nodes[j];
    let clips = dn.vis.clip.is_some() || dn.scroll.is_some();
    if !clips && !dn.collapsing() {
        return Ok(None);
    }
    let box_px = node_box_px(rt, j, s)?;
    Ok(Some(if clips {
        dn.child_clip_axes().intersect(cur_clip, box_px)
    } else {
        intersect(cur_clip, box_px)
    }))
}

fn node_own_fade_paints(rt: &RuntimeCore, j: usize) -> (usize, bool) {
    let dn = &rt.tree.nodes[j];
    let group = dn
        .parent()
        .and_then(|p| rt.paint.inh_scratch.get(p))
        .map_or(0.0, |inh| rt.paint.inh_mod_of(inh).group);
    let retreating = dn.vis.shadows.is_empty() && rt.motion.has_retreating_shadows(dn.id);
    (rt.live_own_paints(j, group) + usize::from(retreating), retreating)
}

#[derive(Clone, Copy, Default)]
struct IsoFrame {
    end: usize,
    parent_box: [f32; 4],
    units_start: usize,
    sub: Option<[f32; 4]>,
    unresolved_multi_paint: bool,
}

/// Closes an open `soft_fade_isolate` candidate in `O(1)`. Collapses `units[frame.units_start..]`
/// into one fade unit iff all emitted subtree paint bounds stay inside `frame.parent_box`,
/// guaranteeing full paint's `in_fade` guard (`build/layers/cold.rs:494`) fires whenever any part
/// of the subtree enters a fade band. Otherwise leaves children expanded and propagates (or
/// rejects, returning `true`) any unresolved multi-paint node (`paints >= 2`).
fn close_iso_frame(
    frame: IsoFrame,
    mut parent: Option<&mut IsoFrame>,
    units: &mut SmallVec<[f32; 4], INLINE_OVERLAP_UNITS>,
) -> bool {
    if let (Some(p), Some(r)) = (parent.as_mut(), frame.sub) {
        union_rect(&mut p.sub, r);
    }
    let contained = match frame.sub {
        None => true,
        Some(r) => {
            let pb = frame.parent_box;
            pb[2] > pb[0]
                && pb[3] > pb[1]
                && r[0] >= pb[0] - OVERLAP_EPS_PX
                && r[1] >= pb[1] - OVERLAP_EPS_PX
                && r[2] <= pb[2] + OVERLAP_EPS_PX
                && r[3] <= pb[3] + OVERLAP_EPS_PX
        }
    };
    if contained {
        units.truncate(frame.units_start);
        if let Some(r) = frame.sub {
            units.push(r);
        }
        return false;
    }
    if frame.unresolved_multi_paint {
        if let Some(p) = parent {
            p.unresolved_multi_paint = true;
        } else {
            return true;
        }
    }
    false
}

fn vertical_sticky_ancestors(rt: &RuntimeCore, root: usize, end: usize) -> Vec<bool> {
    let sub_len = end.saturating_sub(root);
    if !rt.tree.nodes[root].scroll_edges.fade_style.below_sticky
        || !rt.tree.has_sticky
        || sub_len == 0
    {
        return Vec::new();
    }
    let mut defers: Vec<bool> = Vec::new();
    for j in (root + 1)..=end {
        let dn = &rt.tree.nodes[j];
        if dn.hidden() || dn.sticky.as_deref().and_then(|st| st.vertical()).is_none() {
            continue;
        }
        let mut cur = dn.parent();
        while let Some(a) = cur {
            if a <= root {
                break;
            }
            if defers.is_empty() {
                defers.resize(sub_len, false);
            }
            let slot = &mut defers[a - root - 1];
            if *slot {
                break;
            }
            *slot = true;
            cur = rt.tree.nodes[a].parent();
        }
    }
    defers
}

/// Returns `true` when two scrolling fade units inside `cap.node_index` overlap without a shared
/// `soft_fade_isolate` container, when any painting node's bounds cannot be proven finite, or when
/// the sweep exceeds [`MAX_OVERLAP_PAIR_CHECKS`] active-pair comparisons.
pub(super) fn has_unisolated_sibling_overlap(
    rt: &RuntimeCore,
    cap: &OpenRetainedCapture,
    sf_cap: ScrollFadeCapture,
    s: f32,
) -> bool {
    let root = cap.node_index;
    let end = rt.tree.subtree_end(root);
    if end <= root {
        return false;
    }
    let stat_n = (cap.stationary.count as usize).min(POSE_MAX_STATIONARY_SPANS);
    let stationary = &cap.stationary.nodes[..stat_n];
    let defers_sticky = vertical_sticky_ancestors(rt, root, end);
    let mut units: SmallVec<[f32; 4], INLINE_OVERLAP_UNITS> = SmallVec::new();
    let mut clips: SmallVec<(usize, [f32; 4]), INLINE_OVERLAP_CLIPS> = SmallVec::new();
    let mut iso_frames: SmallVec<IsoFrame, INLINE_ISO_FRAMES> = SmallVec::new();
    let mut j = root + 1;
    while j <= end {
        while clips.last().is_some_and(|&(ce, _)| ce < j) {
            clips.pop();
        }
        while iso_frames.last().is_some_and(|f| f.end < j) {
            let Some(frame) = iso_frames.pop() else {
                break;
            };
            if close_iso_frame(frame, iso_frames.last_mut(), &mut units) {
                return true;
            }
        }
        let cur = clips.last().map_or(NO_CLIP, |&(_, c)| c);
        let dn = &rt.tree.nodes[j];
        let j_end = rt.tree.subtree_end(j);
        if dn.hidden()
            || stationary.contains(&j)
            || (j == root + 1 && sf_cap.has_below_sticky_header)
        {
            j = j_end + 1;
            continue;
        }
        let (paints, retreating) = node_own_fade_paints(rt, j);
        let has_child = j_end > j;
        let seen = rt.paint.seen.get(j).copied().unwrap_or(false);
        if seen && retreating {
            return true;
        }
        let defers = defers_sticky.get(j - root - 1).copied().unwrap_or(false);
        if seen && !defers && (paints >= 2 || (paints == 1 && has_child)) {
            let Ok(parent_box) = node_box_px(rt, j, s) else {
                return true;
            };
            iso_frames.push(IsoFrame {
                end: j_end,
                parent_box,
                units_start: units.len(),
                sub: None,
                unresolved_multi_paint: paints >= 2,
            });
        }
        if paints > 0 && seen {
            if paints >= 2 {
                if let Some(frame) = iso_frames.last_mut() {
                    frame.unresolved_multi_paint = true;
                } else {
                    return true;
                }
            }
            if !(paints == 1 && is_transparent_only_text(rt, dn)) {
                let Ok(maybe_box) = node_paint_bounds_px(rt, j, s) else {
                    return true;
                };
                if let Some(r) = maybe_box {
                    let clipped = intersect(r, cur);
                    if clipped[2] > clipped[0] && clipped[3] > clipped[1] {
                        if let Some(frame) = iso_frames.last_mut() {
                            union_rect(&mut frame.sub, clipped);
                        }
                        units.push(clipped);
                    }
                }
            }
        }
        if has_child {
            let Ok(maybe_clip) = node_child_clip_px(rt, j, cur, s) else {
                return true;
            };
            if let Some(next) = maybe_clip {
                if next[2] <= next[0] || next[3] <= next[1] {
                    j = j_end + 1;
                    continue;
                }
                clips.push((j_end, next));
            }
        }
        j += 1;
    }
    while let Some(frame) = iso_frames.pop() {
        if close_iso_frame(frame, iso_frames.last_mut(), &mut units) {
            return true;
        }
    }
    if units.len() <= 1 {
        return false;
    }
    // Skip sorting when already non-decreasing in `y0`. Equal-`y0` ties are permutation-invariant
    // whenever both tied rects satisfy `y0 < y1 - OVERLAP_EPS_PX` (so the vertical break never
    // triggers inside the tie, keeping checked-pair count and symmetric `x` checks identical);
    // sub-epsilon ties fall through to `sort_unstable_by` for exact parity with any tie order.
    let already_ordered = units.windows(2).all(|w| {
        let cmp = w[0][1].total_cmp(&w[1][1]);
        cmp.is_lt()
            || (cmp.is_eq()
                && w[0][1] < w[0][3] - OVERLAP_EPS_PX
                && w[1][1] < w[1][3] - OVERLAP_EPS_PX)
    });
    if !already_ordered {
        units.sort_unstable_by(|a, b| a[1].total_cmp(&b[1]));
    }
    let mut pair_checks = 0usize;
    for (i, &a) in units.iter().enumerate() {
        for &b in &units[(i + 1)..] {
            if b[1] >= a[3] - OVERLAP_EPS_PX {
                break;
            }
            if pair_checks >= MAX_OVERLAP_PAIR_CHECKS {
                return true;
            }
            pair_checks += 1;
            if a[2] > b[0] + OVERLAP_EPS_PX && b[2] > a[0] + OVERLAP_EPS_PX {
                return true;
            }
        }
    }
    false
}