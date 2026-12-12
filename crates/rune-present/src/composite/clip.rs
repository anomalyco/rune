//! Outer-clip normalization and intersection for retained layer instances.

use rune_paint::NO_CLIP;
use rune_paint::{Instance, Kind};

use crate::pose::ClipProvenance;

/// Tolerance (device pixels) when recognizing an outer ancestor clip edge during capture so
/// moving the layer later re-intersects cleanly against the live clip without chopping shifted edges.
const CLIP_MATCH_EPS_PX: f32 = 1e-2;

/// Any clip edge at or past this magnitude is open (`NO_CLIP`), matching `rune-paint`.
const OPEN_EDGE_PX: f32 = 1e6;

/// Normalizes outer ancestor clip edges on captured instances to `NO_CLIP` so translating a
/// retained layer never drags its old viewport/ancestor clip along with its children, while
/// preserving tighter inner rectangular clips authored inside the subtree.
#[doc(hidden)]
pub fn normalize_outer_clip(instances: &mut [Instance], outer_clip_px: [f32; 4]) {
    for inst in instances {
        if matches!(inst.kind(), Some(Kind::LayerEnd)) {
            continue;
        }
        if inst.clip[0] <= outer_clip_px[0] + CLIP_MATCH_EPS_PX {
            inst.clip[0] = NO_CLIP[0];
        }
        if inst.clip[1] <= outer_clip_px[1] + CLIP_MATCH_EPS_PX {
            inst.clip[1] = NO_CLIP[1];
        }
        if inst.clip[2] >= outer_clip_px[2] - CLIP_MATCH_EPS_PX {
            inst.clip[2] = NO_CLIP[2];
        }
        if inst.clip[3] >= outer_clip_px[3] - CLIP_MATCH_EPS_PX {
            inst.clip[3] = NO_CLIP[3];
        }
    }
}

/// Normalizes proven fixed outer clip edges on `instances` and returns whether outer/inner clip
/// provenance is unambiguous (`ClipProvenance::ProvenFixedRect`) or ambiguous
/// (`ClipProvenance::AmbiguousOuterClip`).
///
/// When `outer_clip_was_open` is `true` (capture opened with `NO_CLIP`), every closed clip edge
/// already belongs strictly to an inner clip authored inside the subtree; we only verify that no
/// soft/rounded clip fade (`fade != [0; 4]`) is present. When `outer_clip_was_open` is `false`,
/// any non-zero `fade` or ambiguous edge coincidence between an instance's bounds and
/// `outer_clip_px` declines cleanly instead of guessing which clip owned the edge.
pub fn normalize_outer_clip_checked(
    instances: &mut [Instance],
    outer_clip_px: [f32; 4],
    outer_clip_was_open: bool,
) -> ClipProvenance {
    for inst in instances.iter() {
        if matches!(inst.kind(), Some(Kind::LayerEnd)) {
            continue;
        }
        if inst.fade != [0; 4] {
            return ClipProvenance::AmbiguousOuterClip;
        }
    }
    if outer_clip_was_open {
        return ClipProvenance::ProvenFixedRect;
    }
    if !outer_clip_px.iter().all(|v| v.is_finite()) {
        return ClipProvenance::AmbiguousOuterClip;
    }
    for inst in instances.iter() {
        if matches!(inst.kind(), Some(Kind::LayerEnd)) {
            continue;
        }
        let matches_edge = |edge: f32, outer: f32| {
            edge.abs() < OPEN_EDGE_PX && (edge - outer).abs() <= CLIP_MATCH_EPS_PX
        };
        let has_tighter_inner = (inst.clip[0].abs() < OPEN_EDGE_PX
            && inst.clip[0] > outer_clip_px[0] + CLIP_MATCH_EPS_PX)
            || (inst.clip[1].abs() < OPEN_EDGE_PX
                && inst.clip[1] > outer_clip_px[1] + CLIP_MATCH_EPS_PX)
            || (inst.clip[2].abs() < OPEN_EDGE_PX
                && inst.clip[2] < outer_clip_px[2] - CLIP_MATCH_EPS_PX)
            || (inst.clip[3].abs() < OPEN_EDGE_PX
                && inst.clip[3] < outer_clip_px[3] - CLIP_MATCH_EPS_PX);
        let touches_outer = matches_edge(inst.clip[0], outer_clip_px[0])
            || matches_edge(inst.clip[1], outer_clip_px[1])
            || matches_edge(inst.clip[2], outer_clip_px[2])
            || matches_edge(inst.clip[3], outer_clip_px[3]);
        if has_tighter_inner && touches_outer {
            return ClipProvenance::AmbiguousOuterClip;
        }
    }
    normalize_outer_clip(instances, outer_clip_px);
    ClipProvenance::ProvenFixedRect
}

/// Intersects an instance's axis-aligned clip rectangle `[x0, y0, x1, y1]` with `outer_clip_px`,
/// honoring open `NO_CLIP` edges.
#[inline]
pub fn intersect_instance_clip(inner: [f32; 4], outer_clip_px: [f32; 4]) -> [f32; 4] {
    let x0 = if inner[0].abs() >= OPEN_EDGE_PX {
        outer_clip_px[0]
    } else {
        inner[0].max(outer_clip_px[0])
    };
    let y0 = if inner[1].abs() >= OPEN_EDGE_PX {
        outer_clip_px[1]
    } else {
        inner[1].max(outer_clip_px[1])
    };
    let x1 = if inner[2].abs() >= OPEN_EDGE_PX {
        outer_clip_px[2]
    } else {
        inner[2].min(outer_clip_px[2])
    };
    let y1 = if inner[3].abs() >= OPEN_EDGE_PX {
        outer_clip_px[3]
    } else {
        inner[3].min(outer_clip_px[3])
    };
    [x0, y0, x1.max(x0), y1.max(y0)]
}

/// Intersects a translated top-level retained `Instance`'s clip with `outer_clip_px` while
/// preserving content-local soft-edge fades (`fade[0..3]`) and rounded clip corners (`fade[3]`).
///
/// Returns `Some(cut)` (leaving `inst.clip` and `inst.fade` untouched) whenever `outer_clip_px`
/// non-trivially tightens a rounded clip (`fade[3] != 0`) or an active soft-faded edge
/// (`widths[e].abs() > 0.0`), signaling that the caller must enclose the layer slice once in an
/// outer `Kind::Layer` clipped to `outer_clip_px` rather than recentering corner arcs or
/// double-quantizing 7-bit fade offsets. When only unfaded edges are tightened (e.g. horizontal
/// `truncate_fade` text clipped vertically at top/bottom), narrows `inst.clip = cut` in place with
/// `inst.fade` preserved bit-exact and returns `None`.
#[inline]
pub fn clip_faded_instance_to_outer_rect(
    inst: &mut Instance,
    outer_clip_px: [f32; 4],
) -> Option<[f32; 4]> {
    if matches!(inst.kind(), Some(Kind::LayerEnd)) {
        return None;
    }
    let shifted_clip = inst.clip;
    let cut = intersect_instance_clip(shifted_clip, outer_clip_px);
    if inst.fade == [0; 4] {
        inst.clip = cut;
        return None;
    }
    if cut[2] <= cut[0] || cut[3] <= cut[1] {
        inst.clip = cut;
        inst.fade = [0; 4];
        return None;
    }
    if cut == shifted_clip {
        return None;
    }
    // Non-scope primitives whose vertex-shader quad lies wholly outside or wholly inside
    // `outer_clip_px` never need an enclosing `Kind::Layer` wrapper even when their shared
    // rounded or faded clip rect straddles `outer_clip_px`.
    if !matches!(inst.kind(), Some(Kind::Layer))
        && let Some([qx0, qy0, qx1, qy1]) = inst.quad_bounds()
    {
        if qx1 <= outer_clip_px[0]
            || qx0 >= outer_clip_px[2]
            || qy1 <= outer_clip_px[1]
            || qy0 >= outer_clip_px[3]
        {
            inst.clip = [
                outer_clip_px[0],
                outer_clip_px[1],
                outer_clip_px[0],
                outer_clip_px[1],
            ];
            inst.fade = [0; 4];
            return None;
        }
        if qx0 >= outer_clip_px[0]
            && qy0 >= outer_clip_px[1]
            && qx1 <= outer_clip_px[2]
            && qy1 <= outer_clip_px[3]
        {
            return None;
        }
    }
    if inst.fade[3] != 0 {
        return Some(cut);
    }
    let (widths, _) = rune_paint::unpack_fade(inst.fade);
    for e in 0..4 {
        if cut[e].to_bits() != shifted_clip[e].to_bits() && widths[e].abs() > 0.0 {
            return Some(cut);
        }
    }
    inst.clip = cut;
    None
}
