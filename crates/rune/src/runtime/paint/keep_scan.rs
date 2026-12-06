//! What paint keep asks of each node: its own key, what its fields say, and what the runtime
//! holds for it besides them.

use super::*;

/// Still image placed by the current node's `El::pixels`, consumed by `keep_painted`.
#[derive(Clone, Copy, Default)]
pub(in crate::runtime::paint) enum NodeImage {
    #[default]
    None,
    Held(crate::pixels::Held),
    Unkeepable,
}

/// Updates the stored focus stamp in place without reallocating `prev_focus` when possible.
pub(super) fn sync_focus_stamp(
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    match (&mut k.prev_focus, cur_focus) {
        (Some(prev), Some(cur)) => {
            if prev.as_str() != cur {
                prev.clear();
                prev.push_str(cur);
            }
        }
        (slot, Some(cur)) => *slot = Some(cur.to_owned()),
        (slot, None) => *slot = None,
    }
    k.prev_focus_flags = cur_flags;
    k.prev_default_ring = cur_default_ring;
}

/// Marks only nodes whose painted output can change when focus moves or its visibility flags flip,
/// avoiding a window-wide `PaintKeep::key` invalidation.
pub(super) fn mark_focus_dirty(
    tree: &crate::runtime::types::TreeState,
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    let path_changed = k.prev_focus.as_deref() != cur_focus;
    let flags_changed = k.prev_focus_flags != cur_flags;
    let ring_changed = k.prev_default_ring != cur_default_ring;
    if !path_changed && !flags_changed && !ring_changed {
        return;
    }
    let n = tree.nodes.len();
    let mark_path = |path: &str, moved_at: &mut [bool]| {
        if let Some(f) = tree.index_of_path(path) {
            let mut cur = Some(f);
            while let Some(a) = cur {
                moved_at[a] = true;
                cur = tree.nodes[a].parent;
            }
            // `focus_ring_visible` walks up to the nearest `takes_focus` ancestor, so non-focusable
            // descendants with `focus_fill`, `focus_border`, or `focus_ring` also depend on `f`.
            for j in f + 1..n {
                if tree.nodes[j].parent.is_none_or(|p| p < f) {
                    break;
                }
                if tree.nodes[j].focus.get().is_some_and(|fc| {
                    fc.fill.is_some() || fc.border.is_some() || fc.ring.is_some()
                }) {
                    moved_at[j] = true;
                }
            }
            return;
        }
        // `path` is no longer live (unmounted or scrolled out): mark the deepest surviving prefix
        // ancestor and its chain so `focus_within` and `group_focused` repaint.
        let mut prefix = path;
        while let Some(slash) = prefix.rfind('/') {
            prefix = &prefix[..slash];
            if let Some(a) = tree.index_of_path(prefix) {
                let mut cur = Some(a);
                while let Some(p) = cur {
                    moved_at[p] = true;
                    cur = tree.nodes[p].parent;
                }
                break;
            }
        }
    };
    if path_changed || flags_changed {
        if let Some(prev) = k.prev_focus.as_deref() {
            mark_path(prev, &mut k.moved_at);
        }
        if let Some(cur) = cur_focus
            && k.prev_focus.as_deref() != Some(cur)
        {
            mark_path(cur, &mut k.moved_at);
        }
    }
    if ring_changed {
        for id in [k.prev_default_ring, cur_default_ring].into_iter().flatten() {
            if let Some(&i) = tree.node_index.get(&id)
                && i < n
            {
                k.moved_at[i] = true;
            }
        }
    }
    let (old_kb, new_kb) = (k.prev_focus_flags.0, cur_flags.0);
    if (old_kb || new_kb) && (path_changed || old_kb != new_kb) {
        let old_focus = k.prev_focus.as_deref();
        let old_seg = old_focus.and_then(|p| p.rsplit('/').next());
        let new_seg = cur_focus.and_then(|p| p.rsplit('/').next());
        for (i, node) in tree.nodes.iter().enumerate() {
            if k.moved_at[i] {
                continue;
            }
            if let Some(fc) = node.focus.get()
                && fc.ring.is_some()
                && let Some(key) = fc.ring_for.as_deref()
            {
                let was = old_kb && old_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                let now = new_kb && new_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                if was != now {
                    k.moved_at[i] = true;
                    continue;
                }
            }
            if let Some(vc) = node.vis.cold.get()
                && vc.group_focus.is_some()
                && vc.group_motion.is_none()
                && (node.group_fade || vc.group_opacity.is_some() || vc.group_fill.is_some() || vc.group_border.is_some())
                && crate::runtime::motion::props::group_focused(old_kb, old_focus, node)
                    != crate::runtime::motion::props::group_focused(new_kb, cur_focus, node)
            {
                k.moved_at[i] = true;
            }
        }
    }
    sync_focus_stamp(k, cur_focus, cur_flags, cur_default_ring);
}

/// Single-entry memo key for `inh_keys` across sibling rows sharing `pinh.cold` and non-scroll `Inh` fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) struct InhBaseKey {
    cold: u32,
    opacity: u32,
    paint_opacity: u32,
    hit_opacity: u32,
    scale: u32,
    group: u32,
    clip: [u32; 4],
    paint_clip: [u32; 4],
    mark: u32,
    turn: u32,
    scale_motion: u8,
    flags: u8,
}

impl InhBaseKey {
    #[inline(always)]
    fn of(p: &Inh, cold: u32) -> Self {
        Self {
            cold,
            opacity: p.opacity.to_bits(),
            paint_opacity: p.paint_opacity.to_bits(),
            hit_opacity: p.hit_opacity.to_bits(),
            scale: p.scale.to_bits(),
            group: p.group.to_bits(),
            clip: p.clip.map(f32::to_bits),
            paint_clip: p.paint_clip.map(f32::to_bits),
            mark: p.mark,
            turn: p.turn,
            scale_motion: p.scale_motion as u8,
            flags: p.flags,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn cached_inh_keys(
    cache: &mut Option<(InhBaseKey, u64)>,
    inh_cold: &[InhCold],
    nodes: &[Node],
    has_sticky: bool,
    sticky_frame: &[[f32; 8]],
    i: usize,
    p: &Inh,
    pcold_buf: Option<&InhCold>,
) -> (u64, u64) {
    let (pcold, from_table, is_default) = match pcold_buf {
        Some(c) => (c, false, *c == InhCold::DEFAULT),
        None => match p.cold.checked_sub(1).and_then(|k| inh_cold.get(k as usize)) {
            Some(c) => (c, true, false),
            None => (&InhCold::DEFAULT, true, true),
        },
    };
    let raw_base = if from_table {
        let key = InhBaseKey::of(p, if is_default { 0 } else { p.cold });
        match *cache {
            Some((k, base)) if k == key => base,
            _ => {
                let (_, base) = inh_keys(p, pcold, is_default);
                *cache = Some((key, base));
                base
            }
        }
    } else {
        inh_keys(p, pcold, is_default).1
    };
    let inh_base = if has_sticky {
        let band = nodes[i].parent.map_or(
            [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY],
            |pr| {
                let sf = sticky_frame[pr];
                [sf[0], sf[1], sf[4], sf[5]]
            },
        );
        let mut h = rune_motion::Fx::default();
        h.write_u64(raw_base);
        bits(&mut h, &band);
        h.finish()
    } else {
        raw_base
    };
    let full = shift::inh_key_from_base(inh_base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], pcold.group_rect);
    #[cfg(test)]
    debug_assert_eq!((full, inh_base), inh_keys_for(nodes, has_sticky, sticky_frame, i, p, pcold, is_default));
    (full, inh_base)
}

/// Frame-wide flags hoisted once before `keep_begin`'s `0..n` walk so per-node checks avoid
/// touching empty maps, inactive modal scopes or cold `Node` fields.
pub(super) struct ScanCtx {
    has_dissolve: bool,
    has_modal: bool,
    has_versioned_shape: bool,
    passive_shape_mode: crate::el::visual::PassiveShapeMode,
    has_reveals: bool,
    has_loops: bool,
    has_static_scales: bool,
    has_keeps: bool,
    has_exits: bool,
    collapsed_caret: Option<usize>,
}

impl ScanCtx {
    #[inline]
    pub(super) fn new(rt: &RuntimeCore) -> Self {
        let collapsed_caret = rt
            .edit
            .selectable
            .phase
            .selection()
            .filter(|sel| sel.far.is_none() && sel.anchor == sel.focus)
            .and_then(|_| rt.caret_browse_focus_in(&rt.tree.nodes))
            .map(|(fi, _, _)| fi);
        Self {
            has_dissolve: rt.tree.has_dissolve,
            has_modal: rt.active_modal().is_some(),
            has_versioned_shape: rt.tree.has_versioned_shape,
            passive_shape_mode: rt.paint.passive_shape_mode,
            has_reveals: !rt.motion.reveals_is_empty(),
            has_loops: !rt.motion.loops_is_empty(),
            has_static_scales: !rt.paint.static_scales.is_empty(),
            has_keeps: rt.scroll.requests.has_keeps(),
            has_exits: !rt.scene.exiting().is_empty(),
            collapsed_caret,
        }
    }
}

/// Fills `k.fits` (`static_ok` per node), reusing the whole slice across non-committing frames
/// when neither `nodes_gen` nor `EPOCH` moved.
pub(super) fn fill_fits(rt: &mut RuntimeCore) {
    let n = rt.tree.nodes.len();
    let stamp = (rt.tree.nodes_gen(), current_epoch(), n);
    let k = &mut rt.paint.keep;
    if k.fits_stamp == Some(stamp) && k.fits.len() == n {
        return;
    }
    k.fits.clear();
    k.fits.reserve(n);
    for i in 0..n {
        let o = k.old[i];
        let fits = match k.prev.get(o as usize).filter(|r| o != NONE && r.epoch == rt.tree.nodes[i].epoch) {
            Some(r) => r.fits,
            None => static_ok(&rt.tree.nodes[i]),
        };
        k.fits.push(fits);
    }
    k.fits_stamp = Some(stamp);
}

#[inline]
fn own_key_with(
    rt: &RuntimeCore,
    has_dissolve: bool,
    has_modal: bool,
    has_versioned_shape: bool,
    passive_shape_mode: crate::el::visual::PassiveShapeMode,
    i: usize,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[rt.paint.row_dy[i], rt.paint.row_h[i], rt.paint.row_mask[i]]);
    let dissolve = has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false);
    let additive_parent = has_dissolve
        && rt.tree.nodes[i]
            .parent
            .is_some_and(|p| rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false));
    let modal = !has_modal || rt.modal_member(i);
    h.write_u8((dissolve as u8) | ((modal as u8) << 1) | ((additive_parent as u8) << 2));
    if has_versioned_shape
        && let Some(sb) = rt.tree.nodes[i].vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
        && sb.is_versioned()
    {
        h.write_u64(sb.effective_rev(passive_shape_mode));
    }
    h.finish()
}

#[inline]
pub(super) fn own_and_dynamic(rt: &RuntimeCore, ctx: &ScanCtx, i: usize) -> (u64, bool) {
    let own = own_key_with(rt, ctx.has_dissolve, ctx.has_modal, ctx.has_versioned_shape, ctx.passive_shape_mode, i);
    let k = &rt.paint.keep;
    let fit = k.fits[i] && dynamic_ok_with(rt, ctx, i, &k.ranged);
    (own, fit)
}

#[inline]
fn dynamic_ok_with(rt: &RuntimeCore, ctx: &ScanCtx, i: usize, ranged: &[bool]) -> bool {
    if ranged[i] || rt.paint.row_mask[i] >= 0.0 || ctx.collapsed_caret == Some(i) {
        return false;
    }
    if ctx.has_reveals || ctx.has_loops || ctx.has_static_scales {
        let id = rt.tree.nodes[i].id;
        if (ctx.has_reveals && rt.motion.reveal_fading(id))
            || (ctx.has_loops && rt.motion.has_loop(id))
            || (ctx.has_static_scales && rt.paint.static_scales.contains_key(&id))
        {
            return false;
        }
    }
    if ctx.has_keeps && rt.scroll.hold_of(&rt.tree.nodes[i].path).is_some() {
        return false;
    }
    if ctx.has_exits && rt.subtree_exiting(i) {
        return false;
    }
    true
}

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
///
/// Any descendant whose recorded range contains that folded primitive now points at an instance
/// mutated by `owner`'s clip, fade or opacity, so it cannot be copied independently of `owner`
/// on a later paint (including scroll-shifted reuse when `owner` itself cannot shift).
pub(super) fn unmark_after(k: &mut PaintKeep, owner: usize, start: usize) {
    let hi = k.hi.max(owner + 1);
    for rec in &mut k.recs[owner + 1..hi] {
        for v in rec.inst.iter_mut() {
            if *v as usize > start { *v -= 1; }
        }
        if rec.inst[0] as usize <= start && start < rec.inst[1] as usize {
            rec.keep = false;
        }
    }
    #[cfg(test)]
    { k.unmarked += 1; }
    #[cfg(test)]
    assert!(k.recs[hi..].iter().all(|r| r.inst.iter().all(|&v| v as usize <= start)), "paint keep: a record past {hi} follows layer {owner}'s marker");
}

/// The per-node rows, dissolve flags and modal membership paint reads besides the node.
pub(super) fn own_key(rt: &RuntimeCore, i: usize) -> u64 {
    own_key_with(
        rt,
        rt.tree.has_dissolve,
        rt.active_modal().is_some(),
        rt.tree.has_versioned_shape,
        rt.paint.passive_shape_mode,
        i,
    )
}

/// What a node's own fields say: paint reads nothing for it that changes without a new epoch
/// or a scene value.
pub(super) fn static_ok(n: &Node) -> bool {
    let node_cold_ok = n.cold.get().is_none_or(|c| {
        c.scroll.is_none()
            && c.looping.is_none()
            && c.material.is_none()
            && c.sticky.is_none()
            && c.above.is_none()
            && c.matched.is_none()
            && !c.help_open
    });
    let vis_cold_ok = n.vis.cold.get().is_none_or(|vc| {
        vc.backdrop_blur <= 0.0
            && !vc.clip_in_scroll
            && vc.effect.is_none()
            && vc.shader.is_none()
            && vc.web_image.is_none()
    });
    let text_cold_ok = n.text.as_ref().and_then(|t| t.cold.get()).is_none_or(|tc| {
        tc.links.is_empty()
            && tc.advance_in.is_none()
            && !tc.pills.iter().any(crate::text::PillChip::has_image)
    });
    n.input.is_none()
        && !n.ime_cursor
        && n.live.is_empty()
        && n.vis.surface.is_none()
        && !n.vis_flags.cache()
        && !n.vis_flags.raise()
        && n.static_scale == 1.0
        && !n.scale_track
        && n.vis.mark == 0
        && node_cold_ok
        && vis_cold_ok
        && text_cold_ok
}

/// What the runtime holds for a node besides it: selection and marks (`ranged`, per node),
/// reveals, loops, scales settling, sticky holds, exiting subtrees and folds.
pub(super) fn dynamic_ok(rt: &RuntimeCore, i: usize, ranged: &[bool]) -> bool {
    if ranged[i] || rt.paint.row_mask[i] >= 0.0 || rt.caret_browse_collapsed_on(i).is_some() {
        return false;
    }
    let id = rt.tree.nodes[i].id;
    (!rt.motion.reveal_fading(id))
        && (rt.motion.loops_is_empty() || !rt.motion.has_loop(id))
        && (rt.paint.static_scales.is_empty() || !rt.paint.static_scales.contains_key(&id))
        && (!rt.scroll.requests.has_keeps() || rt.scroll.hold_of(&rt.tree.nodes[i].path).is_none())
        && (rt.scene.exiting().is_empty() || !rt.subtree_exiting(i))
}

#[cfg(test)]
#[path = "keep_scan_tests.rs"]
mod tests;
