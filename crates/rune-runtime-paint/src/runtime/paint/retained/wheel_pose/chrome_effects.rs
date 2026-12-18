//! Spatial disjointness and containment checks for stationary chrome `MaterialDraw` and
//! `BackdropFilterDraw` entries on the GPU pose-only scroll fast path.

use rune_motion::NodeId;
use rune_paint::{Instance, Kind};

use crate::runtime::RuntimeCore;

#[inline]
pub(super) fn rect_finite(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
}

#[inline]
pub(super) fn rects_disjoint(a: [f32; 4], b: [f32; 4]) -> bool {
    rect_finite(a)
        && rect_finite(b)
        && (a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
pub(super) fn rect_contains(outer: [f32; 4], inner: [f32; 4]) -> bool {
    rect_finite(outer)
        && rect_finite(inner)
        && outer[0] <= inner[0]
        && outer[1] <= inner[1]
        && outer[2] >= inner[2]
        && outer[3] >= inner[3]
}

fn target_retained_root(rt: &RuntimeCore, target_viewport: Option<NodeId>) -> Option<NodeId> {
    if let Some(bridge) = rt.paint.present.as_deref() {
        if let Some(armed) = bridge.armed_pose_layer() {
            return Some(armed.root_node);
        }
        if bridge.contents.len() == 1
            && target_viewport.is_none_or(|id| bridge.contents[0].root_node == id)
        {
            return Some(bridge.contents[0].root_node);
        }
    }
    target_viewport
}

fn instance_in_root_pass(instances: &[Instance], idx: usize) -> bool {
    let Some(prefix) = instances.get(..idx) else {
        return false;
    };
    let mut depth = 0usize;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

/// Returns `true` when every `MaterialDraw` sits outside the retained subtree and either misses
/// or fully encloses `outer_clip_px`, and every `BackdropFilterDraw` sits in the root pass
/// outside `retained_span` with its expanded blur reach strictly disjoint from `outer_clip_px`.
pub(super) fn materials_and_backdrop_filters_clear(
    rt: &RuntimeCore,
    outer_clip_px: [f32; 4],
    retained_span: Option<(usize, usize)>,
    target_viewport: Option<NodeId>,
) -> bool {
    if !rt.paint.materials.is_empty() {
        let Some(root_node) = target_retained_root(rt, target_viewport) else {
            return false;
        };
        let Some(&root_idx) = rt.tree.node_index.get(&root_node) else {
            return false;
        };
        let subtree = root_idx..rt.tree.subtree_end(root_idx) + 1;
        for mat in &rt.paint.materials {
            if rt
                .tree
                .node_index
                .get(&mat.id)
                .is_some_and(|mi| subtree.contains(mi))
            {
                return false;
            }
            if !rect_finite(mat.rect) || mat.rect[2] < 0.0 || mat.rect[3] < 0.0 {
                return false;
            }
            let rect = [
                mat.rect[0],
                mat.rect[1],
                mat.rect[0] + mat.rect[2],
                mat.rect[1] + mat.rect[3],
            ];
            if !rects_disjoint(rect, outer_clip_px) && !rect_contains(rect, outer_clip_px) {
                return false;
            }
        }
    }
    for bf in &rt.paint.backdrop_filters {
        let idx = bf.instance as usize;
        if let Some((r_start, r_end)) = retained_span
            && idx >= r_start
            && idx < r_end
        {
            return false;
        }
        let Some(inst) = rt.instances.get(idx) else {
            return false;
        };
        if inst.kind() != Some(Kind::BackdropBlur) || !instance_in_root_pass(&rt.instances, idx) {
            return false;
        }
        let Some(reach) = rune_paint::backdrop_math::blur_source_reach(inst) else {
            return false;
        };
        if !rects_disjoint(reach, outer_clip_px) {
            return false;
        }
    }
    true
}
