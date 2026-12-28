//! Placement helpers for `El::contents()` (CSS `display: contents`) wrappers.

use super::{
    GF, LayoutEngine, MRect, Measurement, UndoRecorder, rect_all_finite, types,
    write_local_override_slot, write_origin_ref, write_plain_geom_slot,
};

/// Walks past active `El::contents()` ancestors to return the nearest enclosing node that owns a
/// layout box in `rune-layout`.
#[inline(always)]
pub(super) fn layout_parent(tree: &types::TreeState, p: usize) -> usize {
    if !tree.node(p).is_contents_active() {
        return p;
    }
    layout_parent_cold(tree, p)
}

#[cold]
#[inline(never)]
fn layout_parent_cold(tree: &types::TreeState, mut p: usize) -> usize {
    while tree.node(p).is_contents_active() {
        let Some(up) = tree.node(p).parent() else { break };
        p = up;
    }
    p
}

/// Temporarily places an active `El::contents()` node at its parent's origin with a zero box so
/// its children (laid out directly inside the enclosing box) receive exact root-space origins
/// during the preorder placement pass.
#[cold]
#[inline(never)]
pub(super) fn place_contents_placeholder(
    m: &mut Measurement<'_>,
    i: usize,
    parent_origin: [f32; 2],
    skip_node_undo: &mut [u64],
) {
    let (tree, undo) = (&mut *m.tree, &mut m.undo);
    let tl = tree.split_layout_mut();
    let mut rec = UndoRecorder::new(undo, skip_node_undo);
    write_plain_geom_slot(tl.local_overrides, &mut tl.nodes[i], i, GF::ZERO, rec.as_mut());
    write_origin_ref(&mut tl.root_origins[i], i, parent_origin, rec.as_mut());
}

/// Resolves each active `El::contents()` node's rect to the union of its visible direct children
/// (bottom-up for nested wrappers) and rebases those children's parent-space `local` rects onto
/// the wrapper's origin without moving their root-space origins.
#[cold]
#[inline(never)]
pub(super) fn apply_contents_bounds(
    m: &mut Measurement<'_>,
    taffy: &LayoutEngine,
    contents_nodes: &[usize],
    skip_node_undo: &mut [u64],
) {
    let mut kids = Vec::new();
    for &c in contents_nodes.iter().rev() {
        let Some(parent) = m.tree.parent_of(c) else { continue };
        let p_origin = m.tree.root_origins[parent];
        kids.clear();
        let mut union: Option<[f32; 4]> = None;
        {
            let tree: &types::TreeState = &m.tree;
            let geom = types::NodeGeom::with_overrides(taffy, &tree.local_overrides);
            for k in tree.children(c) {
                if !tree.is_present(k) {
                    continue;
                }
                kids.push(k);
                let kn = tree.node(k);
                if kn.hidden() || kn.deferred_offscreen() || kn.above.is_some() {
                    continue;
                }
                let (kw, kh) = geom.size(kn);
                if !(kw > 0.0 || kh > 0.0) {
                    continue;
                }
                let [kx, ky] = tree.root_origins[k];
                let r = [kx, ky, kx + kw.max(0.0), ky + kh.max(0.0)];
                if !rect_all_finite(r) {
                    continue;
                }
                union = Some(match union {
                    Some(u) => [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])],
                    None => r,
                });
            }
        }
        let (tree, undo) = (&mut *m.tree, &mut m.undo);
        let tl = tree.split_layout_mut();
        let mut rec = UndoRecorder::new(undo, skip_node_undo);
        let c_origin = if let Some([x0, y0, x1, y1]) = union {
            let local = MRect::new(
                x0 - p_origin[0],
                y0 - p_origin[1],
                (x1 - x0).max(0.0),
                (y1 - y0).max(0.0),
            );
            if rect_all_finite([local.x, local.y, local.w, local.h]) {
                write_local_override_slot(
                    tl.local_overrides,
                    &mut tl.nodes[c],
                    c,
                    local,
                    false,
                    rec.as_mut(),
                );
                if !tl.nodes[c].geom_flags.has(GF::ZERO_INSET) {
                    if let Some(u) = rec.as_mut() {
                        u.record_node(c, &tl.nodes[c]);
                    }
                    tl.nodes[c].geom_flags.set(GF::ZERO_INSET, true);
                }
                write_origin_ref(&mut tl.root_origins[c], c, [x0, y0], rec.as_mut());
                [x0, y0]
            } else {
                p_origin
            }
        } else {
            p_origin
        };
        let shifted = c_origin[0].to_bits() != p_origin[0].to_bits()
            || c_origin[1].to_bits() != p_origin[1].to_bits();
        for &k in &kids {
            let kn = &tl.nodes[k];
            if kn.deferred_offscreen() {
                continue;
            }
            if kn.hidden() {
                if shifted {
                    write_origin_ref(&mut tl.root_origins[k], k, c_origin, rec.as_mut());
                }
                continue;
            }
            if (!shifted && !kn.geom_flags.is_rtl_mirrored_parent())
                || kn.geom_flags.is_zero_target()
            {
                continue;
            }
            let (kw, kh) = types::NodeGeom::with_overrides(taffy, tl.local_overrides).size(kn);
            let [kx, ky] = tl.root_origins[k];
            let rel = MRect::new(kx - c_origin[0], ky - c_origin[1], kw, kh);
            if rect_all_finite([rel.x, rel.y, rel.w, rel.h]) {
                write_local_override_slot(
                    tl.local_overrides,
                    &mut tl.nodes[k],
                    k,
                    rel,
                    false,
                    rec.as_mut(),
                );
            }
        }
    }
}
