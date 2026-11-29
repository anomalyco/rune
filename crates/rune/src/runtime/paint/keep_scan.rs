//! What paint keep asks of each node: its own key, what its fields say, and what the runtime
//! holds for it besides them.

use super::*;

/// Node `i`'s own key and whether it may be copied, as `keep_begin` found them while copying is
/// on (nothing between it and the node's open changes what they read), else asked now.
pub(super) fn own_and_keep(rt: &RuntimeCore, i: usize) -> (u64, bool) {
    let k = &rt.paint.keep;
    if !k.on {
        return (own_key(rt, i), k.fits[i] && dynamic_ok(rt, i, &k.ranged));
    }
    let found = (k.own_at[i], k.keep_at[i]);
    #[cfg(test)]
    assert_eq!(found, (own_key(rt, i), k.fits[i] && dynamic_ok(rt, i, &k.ranged)), "paint keep: node {i} changed between keep_begin and its open");
    found
}

/// A layer opened by node `owner` at instance `start` folded into its one primitive and took its
/// marker out: what its subtree recorded after the marker moves down one. Only nodes recorded
/// after `owner` this paint can have, all below `hi`.
pub(super) fn unmark_after(k: &mut PaintKeep, owner: usize, start: usize) {
    let hi = k.hi.max(owner + 1);
    for rec in &mut k.recs[owner + 1..hi] {
        for v in rec.inst.iter_mut() {
            if *v as usize > start { *v -= 1; }
        }
    }
    #[cfg(test)]
    { k.unmarked += 1; }
    #[cfg(test)]
    assert!(k.recs[hi..].iter().all(|r| r.inst.iter().all(|&v| v as usize <= start)), "paint keep: a record past {hi} follows layer {owner}'s marker");
}

/// The per-node rows and modal membership paint reads besides the node.
pub(super) fn own_key(rt: &RuntimeCore, i: usize) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[rt.paint.row_dy[i], rt.paint.row_h[i], rt.paint.row_mask[i]]);
    let flags = ((rt.tree.has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false)) as u8)
        | ((rt.modal_member(i) as u8) << 1);
    h.write_u8(flags);
    h.finish()
}

/// What a node's own fields say: paint reads nothing for it that changes without a new epoch
/// or a scene value.
pub(super) fn static_ok(n: &Node) -> bool {
    n.input.is_none() && !n.ime_cursor && n.scroll.is_none() && n.looping.is_none() && n.live.is_empty()
        && n.vis.surface.is_none() && n.material.is_none() && !n.vis_flags.cache() && !n.vis_flags.raise()
        && n.vis.backdrop_blur <= 0.0 && n.vis.effect.is_none() && n.vis.pixels.is_none() && n.vis.web_image.is_none()
        && n.sticky.is_none() && n.above.is_none() && n.matched.is_none()
        && !n.cold.get().is_some_and(|c| c.help_open)
        && n.static_scale == 1.0 && !n.scale_track && n.vis.mark == 0
        && n.text.as_ref().is_none_or(|t| t.cold.links.is_empty() && t.cold.advance_in.is_none()
            && !t.cold.pills.iter().any(crate::text::PillChip::has_image))
}

/// What the runtime holds for a node besides it: selection and marks (`ranged`, per node),
/// reveals, loops, scales settling, sticky holds, exiting subtrees and folds.
pub(super) fn dynamic_ok(rt: &RuntimeCore, i: usize, ranged: &[bool]) -> bool {
    let id = rt.tree.nodes[i].id;
    !ranged[i]
        && rt.caret_browse_collapsed_on(i).is_none()
        && !rt.motion.reveal_fading(id)
        && !rt.motion.has_loop(id)
        && (rt.paint.static_scales.is_empty() || !rt.paint.static_scales.contains_key(&id))
        && rt.paint.row_mask[i] < 0.0
        && rt.scroll.hold_of(&rt.tree.nodes[i].path).is_none()
        && (rt.scene.exiting().is_empty() || !rt.subtree_exiting(i))
}

#[cfg(test)]
#[path = "keep_scan_tests.rs"]
mod tests;
