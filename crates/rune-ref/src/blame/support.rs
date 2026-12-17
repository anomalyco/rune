//! Per-primitive predicates and unsupported-hit bookkeeping for the pixel scan.

use crate::{NO_CLIP, Primitive, layer};

use super::{MAX_UNSUPPORTED_HITS, UnsupportedHit, UnsupportedReason};

pub(super) fn all_finite(p: &Primitive) -> bool {
    [
        p.rect,
        p.radii,
        p.fill,
        p.border,
        p.params,
        p.uv,
        p.clip,
        p.fade,
        p.fade_origin.unwrap_or(p.clip),
    ]
    .iter()
    .flatten()
    .all(|v| v.is_finite())
        && p.clip_radii.is_none_or(|r| r.iter().all(|v| v.is_finite()))
        && p.turn.is_none_or(|t| t.iter().all(|v| v.is_finite()))
}

pub(super) fn point_in_rect_aa(p: &Primitive, sx: f32, sy: f32) -> bool {
    if p.clip != NO_CLIP && (sx < p.clip[0] || sy < p.clip[1] || sx >= p.clip[2] || sy >= p.clip[3])
    {
        return false;
    }
    let lo_x = p.rect[0] - 1.0;
    let lo_y = p.rect[1] - 1.0;
    let hi_x = p.rect[0] + p.rect[2].max(0.0) + 1.0;
    let hi_y = p.rect[1] + p.rect[3].max(0.0) + 1.0;
    sx >= lo_x && sx < hi_x && sy >= lo_y && sy < hi_y
}

pub(super) fn layer_scope_may_hit_pixel(
    primitives: &[Primitive],
    start: usize,
    close: usize,
    parent: layer::LayerCtx,
    pt: [f32; 2],
    pad: f32,
) -> bool {
    let p = &primitives[start];
    if p.clip != NO_CLIP
        && (pt[0] < p.clip[0] - 1.0
            || pt[1] < p.clip[1] - 1.0
            || pt[0] >= p.clip[2] + 1.0
            || pt[1] >= p.clip[3] + 1.0)
    {
        return false;
    }
    if !primitives[start + 1..close].iter().all(all_finite) {
        return true;
    }
    let scope = layer::plan_scope(primitives, start, close, parent);
    if !scope.visible && pad <= 1.0 {
        return false;
    }
    let bounds = if scope.visible {
        let [lx, ly, rx, ry] = scope.target_edges;
        if !scope.target_edges.iter().all(|v| v.is_finite()) {
            return true;
        }
        let perspective = layer::layer_perspective(p);
        let affine = (p.params[3] == 3.0).then_some([
            p.border[0],
            p.border[1],
            p.border[2],
            p.border[3],
            p.uv[0],
            p.uv[1],
        ]);
        let turn = if affine.is_some() || perspective.is_some() {
            None
        } else {
            p.turn.filter(|t| t[0] != 0.0)
        };
        match (perspective, affine, turn) {
            (Some(h), _, _) => layer::perspective_bounds([lx - pad, ly - pad, rx + pad, ry + pad], h),
            (None, Some(m), _) => layer::affine_bounds([lx - pad, ly - pad, rx + pad, ry + pad], m),
            (None, None, Some([a, px, py])) => {
                layer::turned_bounds([lx - pad, ly - pad, rx + pad, ry + pad], a, [px, py])
            }
            (None, None, None) => [
                scope.outer[0] - pad,
                scope.outer[1] - pad,
                scope.outer[2] + pad,
                scope.outer[3] + pad,
            ],
        }
    } else {
        // Blurred layer whose child was clamped just outside the viewport: check unclipped union.
        let mut lo = [p.rect[0], p.rect[1]];
        let mut hi = [p.rect[0] + p.rect[2], p.rect[1] + p.rect[3]];
        let mut any = p.rect[2] > 0.0 && p.rect[3] > 0.0;
        for c in &primitives[start + 1..close] {
            if c.params[1] == 8.0 || c.params[1] == 9.0 {
                continue;
            }
            let b = layer::primitive_layer_bounds(c);
            if b[2] <= b[0] || b[3] <= b[1] {
                continue;
            }
            if !any {
                lo = [b[0], b[1]];
                hi = [b[2], b[3]];
                any = true;
            } else {
                lo = [lo[0].min(b[0]), lo[1].min(b[1])];
                hi = [hi[0].max(b[2]), hi[1].max(b[3])];
            }
        }
        if !any {
            return false;
        }
        [lo[0] - pad, lo[1] - pad, hi[0] + pad, hi[1] + pad]
    };
    pt[0] >= bounds[0] && pt[0] < bounds[2] && pt[1] >= bounds[1] && pt[1] < bounds[3]
}

pub(super) fn push_unsupported(
    list: &mut Vec<UnsupportedHit>,
    total: &mut usize,
    truncated: &mut bool,
    index: usize,
    p: &Primitive,
    kind: u32,
    reason: UnsupportedReason,
) {
    *total = total.saturating_add(1);
    if list.len() < MAX_UNSUPPORTED_HITS {
        list.push(UnsupportedHit {
            index,
            node: p.node,
            source: p.source.clone(),
            kind,
            reason,
        });
    } else {
        *truncated = true;
    }
}
