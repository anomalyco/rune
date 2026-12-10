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
                cur = tree.nodes[a].parent();
            }
            // `focus_ring_visible` walks up to the nearest `takes_focus` ancestor, so non-focusable
            // descendants with `focus_fill`, `focus_border`, or `focus_ring` also depend on `f`.
            for j in f + 1..n {
                if tree.nodes[j].parent().is_none_or(|p| p < f) {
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
                    cur = tree.nodes[p].parent();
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
    if path_changed || old_kb != new_kb {
        let old_focus = k.prev_focus.as_deref();
        let old_seg = old_focus.and_then(|p| p.rsplit('/').next());
        let new_seg = cur_focus.and_then(|p| p.rsplit('/').next());
        let check_group = old_kb || new_kb;
        for (i, node) in tree.nodes.iter().enumerate() {
            if k.moved_at[i] {
                continue;
            }
            if let Some(fc) = node.focus.get()
                && fc.ring.is_some()
                && let Some(key) = fc.ring_for.as_deref()
            {
                let was = (fc.ring_always || old_kb) && old_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                let now = (fc.ring_always || new_kb) && new_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                if was != now {
                    k.moved_at[i] = true;
                    continue;
                }
            }
            if check_group && let Some(vc) = node.vis.cold.get()
                && vc.group_focus.is_some()
                && vc.group_motion.is_none()
                && (node.group_fade() || vc.group_opacity.is_some() || vc.group_fill.is_some() || vc.group_border.is_some() || vc.group_radius.is_some())
                && crate::runtime::motion::props::group_focused(old_kb, old_focus, node)
                    != crate::runtime::motion::props::group_focused(new_kb, cur_focus, node)
            {
                k.moved_at[i] = true;
            }
        }
    }
    sync_focus_stamp(k, cur_focus, cur_flags, cur_default_ring);
}

/// Marks only nodes whose link hover/press/focus paint is active on the current or previous
/// frame so idle link-bearing text nodes keep cleanly without poisoning their ancestors.
pub(super) fn mark_links_dirty(tree: &crate::runtime::types::TreeState, k: &mut PaintKeep, cur_links: [Option<NodeId>; 2]) {
    let n = tree.nodes.len();
    for id in k.prev_link_nodes.into_iter().chain(cur_links).flatten() {
        if let Some(&i) = tree.node_index.get(&id) && i < n { k.moved_at[i] = true; }
    }
    k.prev_link_nodes = cur_links;
}

/// Marks every raised or lifted-anchor subtree and its ancestor chain in `k.lifted_excl` so
/// Pass-0 siblings with no lifted descendants record and copy cleanly.
pub(super) fn prepare_lifted(rt: &mut RuntimeCore, tree_order: bool) {
    let nodes = &rt.tree.nodes;
    let n = nodes.len();
    let lifted_anchors = &rt.paint.lifted_anchors;
    let is_lifted_root = |i: usize| {
        nodes[i].vis_flags.raise() || (tree_order && lifted_anchors.binary_search(&i).is_ok())
    };
    let k = &mut rt.paint.keep;
    k.lifted_excl.clear();
    k.lifted_excl.resize(n, false);
    for i in 0..n {
        if is_lifted_root(i) || nodes[i].parent().is_some_and(|p| k.lifted_excl[p]) {
            k.lifted_excl[i] = true;
        }
    }
    for i in (0..n).rev() {
        if k.lifted_excl[i] && let Some(p) = nodes[i].parent() {
            k.lifted_excl[p] = true;
        }
    }
}

/// Inherited state keys for node `i`, folding the enclosing scroll viewport's sticky band when the
/// tree has sticky elements so a resized viewport cannot copy stale `sticky_frame` bounds.
pub(in crate::runtime::paint) fn inh_keys_for(nodes: &[Node], has_sticky: bool, sticky_frame: &[[f32; 8]], i: usize, p: &Inh, c: &InhCold, is_default_cold: bool) -> (u64, u64) {
    let (inh, inh_base) = inh_keys(p, c, is_default_cold);
    if !has_sticky { return (inh, inh_base); }
    let band = nodes[i].parent().map_or([f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY], |pr| {
        let sf = sticky_frame[pr];
        [sf[0], sf[1], sf[4], sf[5]]
    });
    let mut h = rune_motion::Fx::default();
    h.write_u64(inh_base);
    bits(&mut h, &band);
    let base = h.finish();
    (shift::inh_key_from_base(base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], c.group_rect, p.clip, p.paint_clip, c.fade_origin, c.paint_fade_origin), base)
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
        let band = nodes[i].parent().map_or(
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
    let full = shift::inh_key_from_base(inh_base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], pcold.group_rect, p.clip, p.paint_clip, pcold.fade_origin, pcold.paint_fade_origin);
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
    passive_shape_mode: crate::el::PassiveShapeMode,
    has_reveals: bool, has_loops: bool, has_static_scales: bool, has_retreating_shadows: bool,
    has_keeps: bool,
    has_exits: bool,
    has_lifted: bool,
    any_dynamic: bool,
    plain_own: Option<u64>,
    collapsed_caret: Option<usize>,
}

impl ScanCtx {
    #[inline]
    pub(super) fn new(rt: &RuntimeCore, has_ranged: bool) -> Self {
        let collapsed_caret = rt
            .edit
            .selectable
            .phase
            .selection()
            .filter(|sel| sel.far.is_none() && sel.anchor == sel.focus)
            .and_then(|_| rt.caret_browse_focus_in(&rt.tree.nodes))
            .map(|(fi, _, _)| fi);
        let has_dissolve = rt.tree.has_dissolve;
        let has_modal = rt.active_modal().is_some();
        let has_versioned_shape = rt.tree.has_versioned_shapes();
        let has_reveals = !rt.motion.reveals_is_empty();
        let has_loops = !rt.motion.loops_is_empty();
        let has_static_scales = !rt.paint.static_scales.is_empty();
        let has_retreating_shadows = !rt.motion.retreating_shadows.is_empty();
        let has_keeps = rt.scroll.requests.has_keeps();
        let has_exits = !rt.scene.exiting().is_empty();
        let has_row_mask = !rt.paint.row_mask.is_empty();
        let plain_own = (!has_dissolve && !has_modal && !rt.tree.has_cache && !has_versioned_shape
            && rt.paint.row_dy.is_empty() && rt.paint.row_h.is_empty() && !has_row_mask)
            .then(|| {
                let mut h = rune_motion::Fx::default();
                bits(&mut h, &[0.0, -1.0, -1.0]);
                h.write_u8(1 << 1);
                h.finish()
            });
        let any_dynamic = has_ranged || has_row_mask || collapsed_caret.is_some()
            || has_reveals || has_loops || has_static_scales || has_retreating_shadows
            || has_keeps || has_exits;
        Self {
            has_dissolve, has_modal, has_versioned_shape,
            passive_shape_mode: rt.paint.passive_shape_mode,
            has_reveals, has_loops, has_static_scales, has_retreating_shadows,
            has_keeps, has_exits,
            has_lifted: rt.paint.keep.has_lifted,
            any_dynamic, plain_own, collapsed_caret,
        }
    }
}

/// Matches current nodes to previous paint indices via cursor advance, 1-step lookahead, and suffix-only `by_id`.
pub(super) fn match_prev_ids(nodes: &[Node], prev: &[PaintRec], prev_max_id: u64, old: &mut Vec<u32>, by_id: &mut HashMap<NodeId, u32>) -> u64 {
    old.clear(); old.resize(nodes.len(), NONE); by_id.clear();
    let (mut cursor, mut unvisited_lo, mut built, mut cur_max) = (0usize, 0usize, false, 0u64);
    for (i, node) in nodes.iter().enumerate() {
        let id = node.id;
        if id.0 != u64::MAX { cur_max = cur_max.max(id.0.saturating_add(1)); }
        let o = if prev.get(cursor).is_some_and(|r| r.id == id) {
            if unvisited_lo == cursor { unvisited_lo = cursor + 1; }
            Some(cursor)
        } else if id.0 >= prev_max_id { None }
        else if prev.get(cursor + 1).is_some_and(|r| r.id == id) { Some(cursor + 1) }
        else {
            if !built { by_id.extend(prev[unvisited_lo..].iter().enumerate().map(|(d, r)| (r.id, (unvisited_lo + d) as u32))); built = true; }
            by_id.get(&id).map(|&o| o as usize)
        };
        if let Some(o) = o { old[i] = o as u32; cursor = o + 1; }
    }
    cur_max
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
            Some(r) => r.fits(),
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
    passive_shape_mode: crate::el::PassiveShapeMode,
    rev_override: Option<u64>,
    i: usize,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[rt.paint.row_dy_at(i), rt.paint.row_h_at(i), rt.paint.row_mask_at(i)]);
    if rt.tree.nodes[i].virtual_list() {
        h.write_u64(rt.virtual_growth_origin(i).to_bits());
    }
    let dissolve = has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false);
    let additive_parent = has_dissolve
        && rt.tree.nodes[i]
            .parent()
            .is_some_and(|p| rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false));
    let modal = !has_modal || rt.modal_member(i);
    let in_cached = rt.tree.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(false);
    h.write_u8((dissolve as u8) | ((modal as u8) << 1) | ((additive_parent as u8) << 2) | ((in_cached as u8) << 3));
    if has_versioned_shape
        && let Some(sb) = rt.tree.nodes[i].vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
        && sb.is_versioned()
    {
        h.write_u64(rev_override.unwrap_or_else(|| sb.effective_rev(passive_shape_mode)));
    }
    h.finish()
}

#[inline]
pub(super) fn own_and_dynamic(rt: &RuntimeCore, ctx: &ScanCtx, i: usize) -> (u64, bool) {
    let own = match ctx.plain_own {
        Some(default_own) if !rt.tree.nodes[i].virtual_list() => default_own,
        _ => own_key_with(rt, ctx.has_dissolve, ctx.has_modal, ctx.has_versioned_shape, ctx.passive_shape_mode, None, i),
    };
    let k = &rt.paint.keep;
    let fit = k.fits[i] && (!ctx.has_lifted || !k.lifted_excl[i]) && (!ctx.any_dynamic || dynamic_ok_with(rt, ctx, i, &k.ranged));
    (own, fit)
}

#[inline]
fn dynamic_ok_with(rt: &RuntimeCore, ctx: &ScanCtx, i: usize, ranged: &[bool]) -> bool {
    if ranged.get(i).copied().unwrap_or(false) || rt.paint.row_mask_at(i) >= 0.0 || ctx.collapsed_caret == Some(i) {
        return false;
    }
    if ctx.has_reveals || ctx.has_loops || ctx.has_static_scales || ctx.has_retreating_shadows {
        let id = rt.tree.nodes[i].id;
        if (ctx.has_reveals && rt.motion.reveal_fading(id))
            || (ctx.has_loops && rt.motion.has_loop(id))
            || (ctx.has_static_scales && rt.paint.static_scales.contains_key(&id))
            || (ctx.has_retreating_shadows && rt.motion.has_retreating_shadows(id))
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
pub(super) fn unmark_after(k: &mut PaintKeep, owner: usize, start: usize, owner_slot: u8) {
    let hi = k.hi.max(owner + 1);
    for rec in &mut k.recs[owner + 1..hi] {
        if rec.capture_slot != owner_slot { continue; }
        for v in rec.inst.iter_mut() { if *v as usize > start { *v -= 1; } }
        if rec.inst[0] as usize <= start && start < rec.inst[1] as usize { rec.keep = false; }
    }
    RuntimeCore::unmark_dot_cycles_after(k, start, owner_slot);
    #[cfg(test)]
    { k.unmarked += 1; }
    #[cfg(test)]
    assert!(k.recs[hi..].iter().all(|r| r.inst.iter().all(|&v| v as usize <= start)), "paint keep: a record past {hi} follows layer {owner}'s marker");
}

/// The per-node rows, dissolve flags and modal membership paint reads besides the node.
pub(super) fn own_key(rt: &RuntimeCore, i: usize) -> u64 {
    own_key_with(rt, rt.tree.has_dissolve, rt.active_modal().is_some(), rt.tree.has_versioned_shapes(), rt.paint.passive_shape_mode, None, i)
}

/// What a node's own fields say: paint reads nothing for it that changes without a new epoch
/// or a scene value.
pub(super) fn static_ok(n: &Node) -> bool {
    let node_cold_ok = n.cold.get().is_none_or(|c| {
        c.scroll.is_none()
            && c.looping.is_none()
            && c.material.is_none()
            && c.native_view.is_none()
            && c.sticky.is_none()
            && c.above.is_none()
            && c.matched.is_none()
            && c.retained_layer.is_none()
            && !c.help_open
    });
    let vis_cold_ok = n.vis.cold.get().is_none_or(|vc| {
        vc.backdrop_blur <= 0.0
            && !vc.clip_in_scroll
            && !vc.clip_fade_while_moving
            && vc.effect.is_none()
            && vc.shader.is_none() && vc.mask.is_none() && vc.motion_blur.is_none()
            && vc.web_image.is_none()
    }) && !n.scroll_edges.fade_style.has_blur();
    let text_cold_ok = n.text().and_then(|t| t.cold.get()).is_none_or(|tc| {
        tc.advance_in.is_none()
            && !tc.pills.iter().any(crate::text::PillChip::has_image)
    });
    n.input.is_none()
        && !n.ime_cursor()
        && n.live.is_empty()
        && n.vis.surface.is_none()
        && !n.vis_flags.cache()
        && !n.vis_flags.raise()
        && n.static_scale == 1.0
        && !n.scale_track()
        && n.vis.mark == 0
        && node_cold_ok
        && vis_cold_ok
        && text_cold_ok
}

/// What the runtime holds for a node besides it: selection and marks (`ranged`, per node),
/// reveals, loops, scales settling, sticky holds, exiting subtrees and folds.
pub(super) fn dynamic_ok(rt: &RuntimeCore, i: usize, ranged: &[bool]) -> bool {
    if ranged.get(i).copied().unwrap_or(false)
        || (rt.paint.keep.has_lifted && rt.paint.keep.lifted_excl[i])
        || rt.paint.row_mask_at(i) >= 0.0
        || rt.caret_browse_collapsed_on(i).is_some()
    {
        return false;
    }
    let id = rt.tree.nodes[i].id;
    (!rt.motion.reveal_fading(id))
        && (rt.motion.loops_is_empty() || !rt.motion.has_loop(id))
        && (rt.paint.static_scales.is_empty() || !rt.paint.static_scales.contains_key(&id))
        && !rt.motion.has_retreating_shadows(id)
        && (!rt.scroll.requests.has_keeps() || rt.scroll.hold_of(&rt.tree.nodes[i].path).is_none())
        && (rt.scene.exiting().is_empty() || !rt.subtree_exiting(i))
}

impl PaintKeep {
    #[inline]
    pub(in crate::runtime::paint) fn is_recording(&self) -> bool {
        self.recording
    }

    #[inline]
    pub(in crate::runtime::paint) fn recs_len(&self) -> usize {
        self.recs.len()
    }

    #[inline]
    pub(in crate::runtime::paint) fn recording_header(&self, i: usize) -> Option<(u32, u64)> {
        self.recording.then(|| self.recs.get(i).map(|r| (r.inst[0], r.inh))).flatten()
    }

    #[inline]
    pub(in crate::runtime::paint) fn leaf_splice_info(&self, i: usize) -> Option<(NodeId, u32, [u32; 2], u64, bool)> {
        let r = self.recs.get(i)?;
        Some((r.id, r.end, r.inst, r.inh, r.keep))
    }

    /// Maps an emitted `instance_index` back to the deepest recorded node whose subtree span
    /// contains it, or `None` when `PaintKeep` did not record this frame (for example when a node
    /// was lifted out of tree order) or the index is out of range.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
    pub(crate) fn node_for_instance(&self, nodes: &[Node], instance_index: usize) -> Option<usize> {
        if !self.recording || self.recs.len() != nodes.len() {
            return None;
        }
        let target = u32::try_from(instance_index).ok()?;
        let mut best: Option<(usize, u32)> = None;
        for (i, (rec, node)) in self.recs.iter().zip(nodes.iter()).enumerate() {
            if rec.id != node.id || rec.capture_slot != 0 { continue; }
            let [start, end] = rec.inst;
            if start <= target && target < end {
                let span = end - start;
                if best.is_none_or(|(best_i, best_span)| span < best_span || (span == best_span && i > best_i)) {
                    best = Some((i, span));
                }
            }
        }
        best.map(|(i, _)| i)
    }
}

impl RuntimeCore {
    /// Updates `PaintKeep` recorded instance ranges, leaf `own` key, and conservative `ShiftRec`
    /// bounds after splicing `new_insts` into leaf node `i` (with net length change `delta`).
    pub(in crate::runtime::paint) fn apply_keep_leaf_splice(
        &mut self,
        i: usize,
        delta: isize,
        new_insts: &[Instance],
        spliced_rev: u64,
    ) {
        let new_own = own_key_with(self, self.tree.has_dissolve, self.active_modal().is_some(), self.tree.has_versioned_shapes(), self.paint.passive_shape_mode, Some(spliced_rev), i);
        let k = &mut self.paint.keep;
        if delta != 0 {
            for (r_idx, rec) in k.recs.iter_mut().enumerate() {
                if rec.capture_slot != 0 { continue; }
                if r_idx < i {
                    if rec.end as usize > i {
                        rec.inst[1] = (rec.inst[1] as isize + delta) as u32;
                    }
                } else if r_idx == i {
                    rec.inst[1] = (rec.inst[1] as isize + delta) as u32;
                } else {
                    rec.inst[0] = (rec.inst[0] as isize + delta) as u32;
                    rec.inst[1] = (rec.inst[1] as isize + delta) as u32;
                }
            }
        }
        k.recs[i].own = new_own;
        if !new_insts.is_empty() {
            let mut extra = k.shift[i].bounds;
            for q in new_insts {
                extra = shift::union_bounds(extra, shift::reach(q));
            }
            if extra != k.shift[i].bounds {
                k.shift[i].bounds = extra;
                let mut cur = self.tree.nodes[i].parent();
                while let Some(p) = cur {
                    k.shift[p].bounds = shift::union_bounds(k.shift[p].bounds, extra);
                    cur = self.tree.nodes[p].parent();
                }
            }
        }
    }
}

/// Releases excess scratch and cache capacity on `PaintState` when a window or overlay rests.
impl state::PaintState {
    #[inline]
    pub(in crate::runtime) fn idle_paint_state_ready(&self) -> bool {
        !self.keep.off_once
            && self.keep.moved.is_empty()
            && self.paint_rank.is_none()
            && self.element_shaders.is_empty() && self.layer_masks.is_empty() && self.layer_motion_blurs.is_empty() && self.backdrop_filters.is_empty()
            && self.scale_frame.is_none()
            && !self.pixel_snap.easing()
    }

    #[inline]
    pub(in crate::runtime) fn material_flags_bits(&self) -> u8 {
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        let acrylic = (self.windows_acrylic_materials as u8) << 2;
        #[cfg(not(any(test, all(target_os = "windows", feature = "windows-system-material"))))]
        let acrylic = 0;
        (self.native_materials as u8) | ((self.wayland_blur_materials as u8) << 1) | acrylic | ((self.native_dot_cycles as u8) << 3)
    }

    /// Whether the next paint has been forced fresh via `PaintKeep::off_once`.
    #[inline]
    pub(in crate::runtime) fn keep_off_once(&self) -> bool {
        self.keep.off_once
    }

    /// Advances `PaintKeep::frame` without clearing `drawn_rect_wrote`, preserving
    /// `layout_settle_pending()` across same-frame Hold -> Live fallback repaints.
    #[inline]
    pub(in crate::runtime) fn advance_keep_frame(&mut self) {
        self.keep.frame += 1;
    }

    #[inline]
    pub(in crate::runtime) fn record_idle_skip_hits(&mut self, node_count: usize) {
        self.keep.frame_hits = node_count.min(u32::MAX as usize) as u32;
        self.keep.frame_misses = 0;
    }

    #[inline] pub(in crate::runtime) fn clear_web_images(&mut self) { self.web_images.clear(); }
    #[inline] pub(crate) fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw) { self.web_images.push(draw); }
    #[inline] pub(crate) fn web_images(&self) -> &[crate::web_image::WebImageDraw] { &self.web_images }
    #[inline] pub(in crate::runtime) fn clear_native_views(&mut self) { self.native_views.clear(); }
    #[inline] pub(crate) fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw) { self.native_views.push(draw); }
    #[inline] pub(crate) fn native_views(&self) -> &[crate::native_view::NativeViewDraw] { &self.native_views }

    pub(in crate::runtime) fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool {
        if self.unresolved_anchor_warnings.iter().any(|(p, k)| p == path && k == key) {
            return false;
        }
        if self.unresolved_anchor_warnings.len() >= state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
            return false;
        }
        self.unresolved_anchor_warnings.insert((path.to_owned(), key.to_owned()))
    }

    #[cfg(test)]
    pub(in crate::runtime) fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw) {
        self.element_shaders.push(draw);
    }
}

impl RuntimeCore {
    /// Returns the decoded keyed element path (for example `"logout/head"`) responsible for a
    /// `CpuPainter` `NeedsGpu` refusal on the current painted frame, or `None` when the cause is
    /// scene-wide, the element and its ancestors have no key, or `PaintKeep` did not record spans.
    ///
    /// Called only on the cold `NeedsGpu` refusal path so normal frames allocate nothing.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> {
        let node_idx = if let Some(idx) = instance_index {
            self.paint.keep.node_for_instance(&self.tree.nodes, idx)?
        } else if why == crate::render::cpu_boot::NeedsGpu::NativeSurface && !self.surfaces.is_empty() {
            self.tree.nodes.iter().enumerate().find_map(|(i, n)| (n.vis.surface.is_some() && self.paint.seen.get(i).copied().unwrap_or(false)).then_some(i))?
        } else { return None; };
        let label = crate::runtime::commit::path::keyed_scope(&self.tree.nodes[node_idx].path);
        (!label.is_empty()).then_some(label)
    }
}

#[cfg(debug_assertions)]
impl RuntimeCore {
    /// Debug builds: subtree `r` painted what its copy from the last paint would have.
    pub(super) fn keep_check(&mut self, r: usize) {
        if self.keep_atlas_stamp() != self.paint.keep.atlas_stamp { return; }
        let o = self.paint.keep.verify[r] as usize;
        if let Some(plan) = self.paint.keep.verify_shift[r] {
            shift::check_shifted(self, r, o, plan);
            return;
        }
        let k = &self.paint.keep;
        let (now, was) = (k.recs[r], k.prev[o]);
        let prev = super::super::retained::keep::prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let mut differ = Vec::new();
        if !self.keep_check_instances_match(o, k.end[r] as usize - r, was.inst[0], &self.instances[range(now.inst)], prev.instances) { differ.push("instances"); }
        self.check_kept_hits(now, was, &mut differ, |a, b| a == b);
        let len = k.end[r] as usize - r;
        if self.paint.drawn[r..r + len] != k.drawn[o..o + len] || !self.paint.kept_drawn_scale_eq(r, o, len) || !self.paint.kept_seen_eq(r, o, len) { differ.push("drawn rects"); }
        if (0..len).any(|d| inh_key(&self.paint.inh_scratch[r + d], &self.paint.inh_cold) != inh_key(&k.inh[o + d], &k.inh_cold)) { differ.push("inherited state"); }
        if self.tree.has_sticky && self.scroll.sticky_frame[r..r + len] != k.sticky_frame[o..o + len] { differ.push("sticky frames"); }
        if self.hit.overlay_hits[range(now.overlay(&k.rec_extras))] != *prev.overlay { differ.push("overlay hits"); }
        self.check_kept_common_tails(r, now, was, &mut differ, false, true);
    }

    /// Debug builds: compares rebased hit/wheel/help/drop slices in place (zero allocation).
    pub(super) fn check_kept_hits(&self, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, rect_eq: impl Fn([f32; 4], [f32; 4]) -> bool) {
        let k = &self.paint.keep;
        let prev = super::super::retained::keep::prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let (now_hits, was_hits) = (now.hits(&k.rec_extras), was.hits(&k.prev_rec_extras));
        let pair_diff = |a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]| a.len() != b.len() || a.iter().zip(b).any(|(&(i1, r1), &(i2, r2))| i1 != i2 || !rect_eq(r1, r2));
        if pair_diff(&self.hit.hits[range(now_hits)], prev.hits) { differ.push("hits"); }
        if pair_diff(&self.hit.wheel_hits[range(now.wheel(&k.rec_extras))], prev.wheel) { differ.push("wheel hits"); }
        let (ah, bh) = (&self.hit.help_hits[range(now.help(&k.rec_extras))], prev.help);
        if ah.len() != bh.len() || ah.iter().zip(bh).any(|(&(i1, r1, s1, l1), &(i2, r2, s2, l2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize || l1 != l2) { differ.push("help hits"); }
        let (ad, bd) = (&self.hit.drop_hits[range(now.drop_hits(&k.rec_extras))], prev.drop);
        if ad.len() != bd.len() || ad.iter().zip(bd).any(|(&(i1, r1, s1), &(i2, r2, s2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize) { differ.push("drop hits"); }
    }

    /// Debug builds: compares marks, glyph count, atlas pages, and held images shared by
    /// `keep_check` and `shift::check_shifted`, then records any mismatch.
    pub(super) fn check_kept_common_tails(&mut self, r: usize, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, shifted: bool, allow_image_race: bool) {
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        if self.track_marks && self.marks.get(range(now.inst)) != super::super::retained::keep::prev_paint_slices(&self.paint, was).marks { differ.push("marks"); }
        let k = &self.paint.keep;
        if now.glyphs != was.glyphs { differ.push("glyph count"); }
        if k.pages[range(now.pages(&k.rec_extras))] != k.prev_pages[range(was.pages(&k.prev_rec_extras))] { differ.push("atlas pages"); }
        let was_images = was.images(&k.prev_rec_extras);
        if k.images[range(now.images(&k.rec_extras))] != k.prev_images[range(was_images)] { differ.push("held images"); }
        if !differ.is_empty() && !(allow_image_race && self.held_images_raced(was_images, differ)) {
            let path = self.tree.nodes[r].path.as_str();
            self.paint.keep.record_mismatch(shifted, path, differ);
        }
    }

    /// Whether a debug check mismatch is explained by a held image changing after `keep_or_paint`'s `can_hold`.
    fn held_images_raced(&self, was_images: [u32; 2], differ: &[&str]) -> bool {
        let imgs = was_images[0] as usize..was_images[1] as usize;
        !imgs.is_empty() && differ.contains(&"held images")
            && differ.iter().all(|&d| matches!(d, "held images" | "instances" | "marks"))
            && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h))
    }
}

#[path = "build/upload_prefix.rs"]
mod upload_prefix;

#[cfg(test)]
#[path = "keep_scan_tests.rs"]
mod tests;
