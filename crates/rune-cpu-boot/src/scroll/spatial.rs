//! Spatial-node helpers for scroll comparison: effective instance translation and clip/fade chain compatibility.

use rune_paint::{Instance, SpatialNode};

use super::super::bin::covers;
use super::super::shade::Clip;

/// Whether each clip edge of `a` either stayed equal to `b` or shifted with `(dx, dy)`.
#[inline]
pub(super) fn clip_edges_compatible(a: [f32; 4], b: [f32; 4], dx: i32, dy: i32) -> bool {
    let (fdx, fdy) = (dx as f32, dy as f32);
    let ok = |ae: f32, be: f32, d: f32| ae == be || ae == be + d;
    ok(a[0], b[0], fdx) && ok(a[1], b[1], fdy) && ok(a[2], b[2], fdx) && ok(a[3], b[3], fdy)
}

/// Pixels whose centres lie where `a`'s clip is whole now and `b`'s clip was whole `(dx, dy)` back.
pub(super) fn overlap_rect(a: &Instance, b: &Instance, dx: i32, dy: i32, size: (u32, u32)) -> [u32; 4] {
    let inset = Clip::of(a).inset();
    let (w, h) = (size.0 as f32, size.1 as f32);
    let whole = |c: [f32; 4]| [(c[0] + inset[0]).max(0.0), (c[1] + inset[1]).max(0.0), (c[2] - inset[2]).min(w), (c[3] - inset[3]).min(h)];
    let (nw, ow) = (whole(a.clip), whole(b.clip));
    let (x0, y0) = (nw[0].max(ow[0] + dx as f32), nw[1].max(ow[1] + dy as f32));
    let (x1, y1) = (nw[2].min(ow[2] + dx as f32), nw[3].min(ow[3] + dy as f32));
    [
        (x0 - 0.5).ceil().max(0.0) as u32,
        (y0 - 0.5).ceil().max(0.0) as u32,
        ((x1 - 0.5).floor() + 1.0).max(0.0) as u32,
        ((y1 - 0.5).floor() + 1.0).max(0.0) as u32,
    ]
}

/// An instance as the renderer draws it: translated by its spatial node's flattened offset and
/// stripped of its spatial id so ordinary byte/clip comparisons apply.
#[inline]
pub(super) fn effective_instance(nodes: &[SpatialNode], i: &Instance) -> Instance {
    let sid = i.spatial_id();
    if sid == 0 {
        return *i;
    }
    let sn = crate::spatial_node_at(nodes, sid);
    let mut out = *i;
    out.translate(sn.offset[0], sn.offset[1]);
    out.with_spatial_id(0)
}

/// A spatial node's window-space clip/fade mask evaluated as a local clip.
#[inline]
fn node_clip(node: SpatialNode, stops: [f32; 2]) -> Clip {
    let mut probe = <Instance as bytemuck::Zeroable>::zeroed();
    probe.clip = node.clip;
    probe.fade = node.fade;
    Clip::of_stops(&probe, stops)
}

/// Whether new spatial chain `sid` renders identically to the old chain shifted by `(dx, dy)`
/// over tile `r` and its previous source `back`.
pub(super) fn spatial_compatible(
    new_nodes: &[SpatialNode],
    old_nodes: &[SpatialNode],
    sid: u16,
    dx: i32,
    dy: i32,
    r: [f32; 4],
    back: [f32; 4],
    stops: [f32; 2],
) -> bool {
    if sid == 0 {
        return true;
    }
    let (fdx, fdy) = (dx as f32, dy as f32);
    let mut cur = sid;
    for _ in 0..4 {
        let na = crate::spatial_node_at(new_nodes, cur);
        let nb = crate::spatial_node_at(old_nodes, cur);
        if na.opacity.to_bits() != nb.opacity.to_bits() || na.fade != nb.fade {
            return false;
        }
        let same_clip = na.clip.iter().zip(nb.clip.iter()).all(|(a, b)| a.to_bits() == b.to_bits());
        let integral = |c: &[f32; 4]| {
            c.iter().all(|v| v.is_finite() && v.fract() == 0.0 && v.abs() <= 16_777_216.0)
        };
        let shifted_clip = integral(&na.clip)
            && integral(&nb.clip)
            && na.clip[0] == nb.clip[0] + fdx
            && na.clip[1] == nb.clip[1] + fdy
            && na.clip[2] == nb.clip[2] + fdx
            && na.clip[3] == nb.clip[3] + fdy;
        let ok = if shifted_clip {
            true
        } else if same_clip {
            covers(None, &node_clip(na, stops), r)
                && covers(None, &node_clip(nb, stops), back)
        } else {
            false
        };
        if !ok {
            return false;
        }
        let pa = ((na.meta >> 8) & 0xFF) as u16;
        let pb = ((nb.meta >> 8) & 0xFF) as u16;
        if pa != pb {
            return false;
        }
        if pa == 0 {
            break;
        }
        cur = pa;
    }
    true
}
