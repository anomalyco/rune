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
                && (node.group_fade() || vc.group_opacity.is_some() || vc.group_fill.is_some() || vc.group_border.is_some())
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
            has_versioned_shape: rt.tree.has_versioned_shapes(),
            passive_shape_mode: rt.paint.passive_shape_mode,
            has_reveals: !rt.motion.reveals_is_empty(), has_loops: !rt.motion.loops_is_empty(),
            has_static_scales: !rt.paint.static_scales.is_empty(), has_retreating_shadows: !rt.motion.retreating_shadows.is_empty(),
            has_keeps: rt.scroll.requests.has_keeps(),
            has_exits: !rt.scene.exiting().is_empty(),
            has_lifted: rt.paint.keep.has_lifted,
            collapsed_caret,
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
    passive_shape_mode: crate::el::PassiveShapeMode,
    rev_override: Option<u64>,
    i: usize,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[rt.paint.row_dy[i], rt.paint.row_h[i], rt.paint.row_mask[i]]);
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
    let own = own_key_with(rt, ctx.has_dissolve, ctx.has_modal, ctx.has_versioned_shape, ctx.passive_shape_mode, None, i);
    let k = &rt.paint.keep;
    let fit = k.fits[i] && (!ctx.has_lifted || !k.lifted_excl[i]) && dynamic_ok_with(rt, ctx, i, &k.ranged);
    (own, fit)
}

#[inline]
fn dynamic_ok_with(rt: &RuntimeCore, ctx: &ScanCtx, i: usize, ranged: &[bool]) -> bool {
    if ranged[i] || rt.paint.row_mask[i] >= 0.0 || ctx.collapsed_caret == Some(i) {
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
pub(super) fn unmark_after(k: &mut PaintKeep, owner: usize, start: usize) {
    let (hi, owner_slot) = (k.hi.max(owner + 1), k.recs[owner].capture_slot);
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
    if ranged[i]
        || (rt.paint.keep.has_lifted && rt.paint.keep.lifted_excl[i])
        || rt.paint.row_mask[i] >= 0.0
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

    /// Releases excess capacity in `PaintKeep`'s stale swap buffers and live record arrays at rest
    /// while keeping the last paint's `recs`/`shift`/`pages` intact for the next paint.
    pub(in crate::runtime) fn rest(&mut self, live_nodes: usize, live_inst: usize, idle_rest: bool) {
        use crate::runtime::rest::{shrink_clear, shrink_map, shrink_vec};
        let nf = (live_nodes.saturating_mul(2)).max(64);
        let scratch_nf = if idle_rest { 64 } else { nf };
        let inst_floor = if idle_rest { 256 } else { live_inst.max(256) };
        shrink_vec(&mut self.recs, nf);
        shrink_vec(&mut self.shift, nf);
        shrink_vec(&mut self.pages, 64);
        shrink_vec(&mut self.images, 64); shrink_vec(&mut self.dot_cycles, 16);
        shrink_vec(&mut self.moved, 64);
        shrink_clear(&mut self.prev, scratch_nf);
        shrink_clear(&mut self.prev_shift, scratch_nf);
        shrink_clear(&mut self.prev_pages, 64);
        shrink_clear(&mut self.prev_images, 64); shrink_clear(&mut self.prev_dot_cycles, 16);
        shrink_clear(&mut self.instances, inst_floor);
        shrink_clear(&mut self.marks, inst_floor);
        for v in [&mut self.hits, &mut self.wheel] { shrink_clear(v, scratch_nf); }
        shrink_clear(&mut self.overlay, 32);
        shrink_clear(&mut self.help, 32);
        shrink_clear(&mut self.drop, 32);
        shrink_clear(&mut self.drawn, scratch_nf);
        shrink_clear(&mut self.drawn_scale, scratch_nf);
        shrink_clear(&mut self.inh, scratch_nf);
        shrink_clear(&mut self.inh_cold, 32);
        shrink_clear(&mut self.sticky_frame, 32);
        for v in [&mut self.seen, &mut self.moved_at, &mut self.clean, &mut self.fits, &mut self.ranged, &mut self.keep_at, &mut self.lifted_excl] {
            shrink_clear(v, scratch_nf);
        }
        for v in [&mut self.old, &mut self.end] { shrink_clear(v, scratch_nf); }
        shrink_clear(&mut self.own_at, scratch_nf);
        shrink_clear(&mut self.open, 64);
        self.fits_stamp = None;
        self.base_cache = None;
        self.by_id.clear(); self.prev_max_id = 0; self.retained.rest(idle_rest);
        shrink_map(&mut self.by_id, scratch_nf);
        #[cfg(debug_assertions)]
        {
            shrink_clear(&mut self.verify, scratch_nf);
            shrink_clear(&mut self.verify_shift, scratch_nf);
        }
        self.cycles.rest();
    }

    /// O(1) retained heap bytes of `PaintKeep`'s swap arenas, hit/geometry buffers, and scan tables.
    #[inline]
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }
        #[cfg(debug_assertions)] let dbg = vb(&self.verify) + vb(&self.verify_shift);
        #[cfg(not(debug_assertions))] let dbg = 0;
        vb(&self.instances) + vb(&self.marks) + vb(&self.recs) + vb(&self.prev) + vb(&self.shift) + vb(&self.prev_shift)
            + vb(&self.hits) + vb(&self.wheel) + vb(&self.overlay) + vb(&self.help) + vb(&self.drop)
            + vb(&self.drawn) + vb(&self.drawn_scale) + vb(&self.seen) + vb(&self.inh) + vb(&self.inh_cold) + vb(&self.sticky_frame)
            + vb(&self.pages) + vb(&self.prev_pages) + vb(&self.images) + vb(&self.prev_images) + vb(&self.dot_cycles) + vb(&self.prev_dot_cycles)
            + vb(&self.moved) + vb(&self.moved_at) + self.prev_focus.as_ref().map_or(0, String::capacity)
            + vb(&self.old) + vb(&self.end) + vb(&self.clean) + vb(&self.fits) + vb(&self.ranged) + vb(&self.own_at) + vb(&self.keep_at) + vb(&self.lifted_excl) + vb(&self.open)
            + self.by_id.capacity().saturating_mul(size_of::<(NodeId, u32)>() + 1) + self.retained.retained_bytes() + dbg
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

pub(in crate::runtime::paint) fn rest_paint_state(ps: &mut state::PaintState, live_nodes: usize, live_inst: usize, idle_rest: bool, tree: &types::TreeState) {
    use crate::runtime::rest::{shrink_clear, shrink_map, shrink_set, shrink_vec};
    let nf = (live_nodes.saturating_mul(2)).max(64);
    shrink_vec(&mut ps.inh_scratch, nf); shrink_vec(&mut ps.inh_cold, 32); shrink_vec(&mut ps.drawn, nf);
    shrink_vec(&mut ps.element_shaders, 16); shrink_vec(&mut ps.layer_masks, 16); shrink_vec(&mut ps.layer_motion_blurs, 16); shrink_vec(&mut ps.layer_scroll_fade_blurs, 16); shrink_vec(&mut ps.backdrop_filters, 16); shrink_vec(&mut ps.open_sfb_exempt, 8);
    for v in [&mut ps.row_dy, &mut ps.row_h, &mut ps.row_mask, &mut ps.drawn_scale] { shrink_vec(v, nf); }
    ps.edge_top.retain(|id, _| tree.node_index.contains_key(id));
    shrink_map(&mut ps.edge_top, 32);
    shrink_vec(&mut ps.seen, nf); shrink_vec(&mut ps.turn_scratch, 16); shrink_vec(&mut ps.unturned_drawn, 16);
    shrink_vec(&mut ps.self_origin_delta, 16); shrink_vec(&mut ps.offset_snap_now, 16); shrink_vec(&mut ps.row_lifts, 16);
    shrink_vec(&mut ps.layer_paint_order, 32); shrink_vec(&mut ps.lifted_anchors, 16); shrink_vec(&mut ps.dissolve_scratch, 32);
    shrink_clear(&mut ps.glyph_scratch, 64); shrink_clear(&mut ps.deco_scratch, 32); shrink_clear(&mut ps.piece_spans_scratch, 32);
    shrink_clear(&mut ps.pill_icons_scratch, 16); shrink_clear(&mut ps.pill_images_scratch, 16);
    for v in [&mut ps.bare_scratch, &mut ps.bare_all_scratch] { shrink_clear(v, 16); }
    shrink_clear(&mut ps.pages_scratch, 16); shrink_clear(&mut ps.quad_inst_scratch, 64); shrink_clear(&mut ps.extra_carets_scratch, 8);
    for v in [&mut ps.order_first, &mut ps.order_next, &mut ps.order_base_rank] { shrink_clear(v, 32); }
    for v in [&mut ps.order_lifted, &mut ps.order_above] { shrink_clear(v, 16); }
    shrink_clear(&mut ps.order_ranks, 32); shrink_clear(&mut ps.order_lifted_pos, 32); shrink_vec(&mut ps.layer_scratch, 32);
    for v in [&mut ps.cache_live_scratch, &mut ps.cache_check_scratch, &mut ps.cache_inside_scratch] { shrink_vec(v, 32); }
    shrink_vec(&mut ps.cache_paint_scratch, 32);
    shrink_vec(&mut ps.materials, 16); shrink_vec(&mut ps.web_images, 16); shrink_vec(&mut ps.native_views, 16); shrink_vec(&mut ps.ca_dot_candidates, 16); shrink_vec(&mut ps.host_dot_cycles, 16);
    shrink_vec(&mut ps.wayland_material_blurs, 16); shrink_vec(&mut ps.material_fallbacks, 16); shrink_vec(&mut ps.icon_aprons, 16); shrink_vec(&mut ps.pixel_probes, 16);
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    shrink_vec(&mut ps.windows_material_draws, 16);
    if let Some(rank) = ps.paint_rank.as_mut() { shrink_vec(rank, nf); }
    shrink_map(&mut ps.node_caches, 16); shrink_map(&mut ps.text_rows, 16);
    shrink_map(&mut ps.static_scales, 16); shrink_map(&mut ps.icon_anim_clocks, 16); shrink_map(&mut ps.last_anchor_targets, 16);
    ps.unresolved_anchor_warnings.retain(|(path, _)| {
        tree.path_ids.get(path.as_str()).is_some_and(|id| tree.node_index.contains_key(id))
    });
    while ps.unresolved_anchor_warnings.len() > state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
        let Some(victim) = ps.unresolved_anchor_warnings.iter().next().cloned() else { break };
        ps.unresolved_anchor_warnings.remove(&victim);
    }
    shrink_set(&mut ps.unresolved_anchor_warnings, 16);
    ps.pixel_snap.rest(&tree.node_index);
    ps.text_quads.rest(idle_rest, |id| {
        tree.node_index.get(&id).is_some_and(|&i| !idle_rest || ps.seen.get(i).copied().unwrap_or(false))
    });
    ps.gradient_glyphs.rest();
    ps.fast.rest(tree);
    ps.keep.rest(live_nodes, live_inst, idle_rest);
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

#[path = "build/upload_prefix.rs"]
mod upload_prefix;

#[cfg(test)]
#[path = "keep_scan_tests.rs"]
mod tests;
