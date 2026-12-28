use super::*;

#[doc(hidden)] pub mod cold;
#[doc(hidden)] pub mod demote_input;
mod enter;
#[doc(hidden)] pub mod iter;
#[doc(hidden)] pub mod node_prep;
#[doc(hidden)] pub mod plain_reuse;
#[doc(hidden)] pub mod source;
#[doc(hidden)] pub mod text_prep;

use cold::{pack_cold_owned_with, pack_cold_ref};
use node_prep::{inherit_hover_within, take_foreground};
use source::{
    ChildEnv, ColdMeta, DoneNode, FlattenEl, Picture, ScrollXChild, StyleBuf, apply_scroll_x_child,
    picture_key, picture_side,
};
#[doc(hidden)] pub use source::{FlattenTarget, Place};
#[doc(hidden)] pub use source::{fit_room, fitted, pixel_ratio};
use text_prep::{prepare_text, text_measure_key};

#[doc(hidden)] pub use super::path::in_scope;
#[doc(hidden)] pub use super::path::node_path;
use super::path::push_segment;
#[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
use super::path::segment_matches_key;
#[cfg(any(test, feature = "test-helpers"))]
use super::path::push_usize;

#[doc(hidden)] pub fn flatten_with_buf(
    el: El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    if t.path_buf.capacity() < t.path_buf.len() + 128 {
        t.path_buf.reserve(128);
    }
    iter::flatten_owned(el, at, t)
}

struct MemoRecord {
    built: Option<(u64, bool)>,
    list: Option<u64>,
    inherited: memo_reuse::InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

struct NodeExit {
    #[doc(hidden)] pub id: NodeId,
    slot: SlotId,
    me: usize,
    #[doc(hidden)] pub style: CompactStyle,
    measure: Option<u64>,
    secure_measure: bool,
    has_memo_record: bool,
    children_dirty: bool,
    child_mark: usize,
    child_slots_mark: usize,
    node_count: usize,
    next_old_child: Option<types::NodeSlot>,
    saved_path: Option<String>,
    prev_len: usize,
    frozen_before: usize,
    #[doc(hidden)] pub env: ChildEnv,
    child_count: usize,
    extra_children: Vec<El>,
}

enum NodeOutcome<K> {
    Done(DoneNode),
    Continue(NodeExit, Option<MemoRecord>, K, Option<crate::memo::BuiltRc>),
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn flatten_node<E: FlattenEl>(
    el: E,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    let res = match enter_node(el, at, None, t) {
        NodeOutcome::Done(done) => (done.slot, done.dirty),
        NodeOutcome::Continue(exit, memo_record, children, retained) => {
            E::drive_children(exit, memo_record, children, retained, t)
        }
    };
    if at.parent.is_none() {
        t.tree.set_root_slot(Some(res.0.0 as usize));
    }
    res
}

#[inline(never)]
fn enter_node<E: FlattenEl>(
    mut el: E,
    at: Place,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> NodeOutcome<E::Children> {
    let Place {
        parent,
        parent_row,
        parent_sx,
        ..
    } = at;
    let scale = t.scale;
    let enter::PrefixState {
        memo_record,
        old_slot,
        lang,
        mut header,
    } = match enter::enter_node_prefix(el.as_el(), at, hint_slot, t) {
        Ok(state) => state,
        Err(done) => return NodeOutcome::Done(done),
    };
    let is_contents = parent.is_some()
        && !header.hidden
        && el.as_el().cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.contents && r.above.is_none());
    if is_contents {
        use crate::el::VisualFlags as VF;
        header.vis_flags.set(VF::HIT | VF::CONTINUOUS_CORNERS | VF::PLUS_LIGHTER | VF::CACHE | VF::RAISE | VF::RIDE_TRAILING, false);
    }
    let (mut s, mut input) = el.new_scratch(header.in_secure);
    if !is_contents && let Some(sx) = parent_sx {
        apply_scroll_x_child(el.style_mut(&mut s), sx);
    }
    if header.inherited_whole_rows
        && el.as_el().cold.growth.is_some()
        && needs_whole_rows(el.style(&s))
    {
        el.style_mut(&mut s).set_whole_rows();
    }
    let demoted = input.is_some() && { let nc = el.as_el().handlers.cursor.is_none(); demote_input::try_demote(&mut input, el.text_mut(&mut s), nc, header.in_secure) };
    let (mut measure, secure_measure, frozen_live_state) = {
        let text = el.text_mut(&mut s);
        if text.is_some() {
            prepare_node_text(text, input.as_deref(), old_slot, lang, &header, t)
        } else {
            (None, false, None)
        }
    };
    if t.memo_ctx.foreground.is_some() {
        let (text_m, vis_m) = el.text_and_vis_mut(&mut s);
        take_foreground(text_m, input.as_deref_mut(), vis_m, t.memo_ctx.foreground);
    }
    if let Some(link) = el.vis(&s).cold.get().and_then(|v| v.shape_builder.as_deref()).and_then(crate::runtime::hooks::mount_shape_link) {
        el.vis_mut(&mut s).cold_mut().shape_builder = Some(link);
    }
    if !is_contents && el.vis(&s).border_layout {
        let (style, vis) = el.style_mut_and_vis(&mut s);
        device::border(style, vis, scale);
    }
    if !is_contents && let Some(metrics) = el.as_el().cold.list_disc {
        device::disc(el.style_mut(&mut s), metrics, scale);
    }
    if header.mirror {
        let has_grad = el
            .as_el()
            .text
            .as_deref()
            .is_some_and(TextSpec::has_text_gradient);
        let (text_m, vis_m) = el.text_and_vis_mut(&mut s);
        mirror_node(vis_m, text_m, header.pin, has_grad);
    }
    let (hover_within_idx, hover_within_overflow) = inherit_hover_within(
        el.vis(&s),
        el.as_el().cold.above.as_ref(),
        parent,
        t.tree,
    );
    let pixel_aspect = if !is_contents && el.vis(&s).pixels.is_some() {
        resolve_pixel_aspect(el.vis(&s), el.style(&s))
    } else {
        None
    };
    if let Some(ratio) = pixel_aspect.filter(|&r| r > 0.0) {
        let pic_measure = apply_picture_ratio(el.style_mut(&mut s), ratio);
        measure = measure.or(pic_measure);
    }
    let aspect_fit = if is_contents {
        None
    } else {
        let af = el.as_el().cold.aspect_fit;
        (af > 0.0).then(|| {
            let room = fit_room(el.style(&s), parent_row);
            Box::new((af, el.replace_style(&mut s, room)))
        })
    };
    let child_sx = if is_contents {
        parent_sx
    } else if el
        .as_el()
        .cold
        .get()
        .is_some_and(|c| c.scroll.is_some() && c.scroll_axes.x())
    {
        let (sx, set_row) = resolve_scroll_x_child(el.as_el());
        if set_row {
            el.style_mut(&mut s).set_flex_direction(FlexDirection::Row);
        }
        Some(sx)
    } else {
        None
    };
    if !is_contents
        && parent.is_some()
        && let Some(c) = el.as_el().cold.get()
        && !c.live.is_empty()
    {
        let (live_w, live_h) = resolve_live_size(&c.live, old_slot, t);
        if let Some(w) = live_w {
            el.style_mut(&mut s).set_width(w);
        }
        if let Some(h) = live_h {
            el.style_mut(&mut s).set_height(h);
        }
    }
    let retained_siblings_built = (retained::retained_region_active()
        && parent_sx.is_none()
        && child_sx.is_none()
        && header.on_path.is_none()
        && t.memo_ctx.retained.is_some())
    .then(|| {
        el.as_el()
            .cold
            .get()
            .and_then(|c| c.expanded_memo.as_ref())
            .filter(|b| b.retained_siblings.is_some())
            .cloned()
    })
    .flatten();
    let (key, handlers, text, vis, cold, style, children) = el.finish(s);
    let (vis, style, measure) = if is_contents {
        (Visual::default(), contents_placeholder_style(parent_row), None)
    } else {
        (vis, style.into_owned(), measure)
    };
    let cold_is_empty = E::cold_is_empty(&cold);
    let mut cold = Some(cold);
    let exit = enter::push_flattened_node(
        enter::PushNode {
            header,
            parent,
            key,
            handlers,
            text,
            vis,
            cold_is_empty,
            style,
            demoted,
            input,
            pixel_aspect,
            aspect_fit,
            hover_within_idx,
            hover_within_overflow,
            measure,
            secure_measure,
            frozen_live_state,
            child_sx,
        },
        &mut |meta: ColdMeta, allow_recycle: bool| {
            cold.take()
                .map_or_else(crate::cold::Cold::default, |c| {
                    E::pack_cold(c, meta, allow_recycle)
                })
        },
        t,
    );
    if E::children_is_empty(&children) && exit.extra_children.is_empty() {
        E::recycle_empty_children(children);
        return NodeOutcome::Done(finish_node(exit, memo_record, &[], t));
    }
    NodeOutcome::Continue(exit, memo_record, children, retained_siblings_built)
}

#[cold]
#[inline(never)]
fn needs_whole_rows(st: &CompactStyle) -> bool {
    !st.whole_rows()
        && !st.no_whole_rows()
        && st.display() == Display::Flex
        && st.flex_direction() == FlexDirection::Column
        && st.flex_wrap() == FlexWrap::NoWrap
}

#[inline(never)]
fn prepare_node_text(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    input: Option<&InputSpec>,
    old_slot: Option<types::NodeSlot>,
    lang: Option<crate::text::Language>,
    header: &enter::NodeHeader,
    t: &mut FlattenTarget<'_, '_>,
) -> (Option<u64>, bool, Option<enter::FrozenLiveState>) {
    let scale = t.scale;
    let old_node = old_slot.and_then(|s| t.tree.get_node(s));
    let old_text = old_node
        .filter(|old| old.input.is_none())
        .and_then(Node::text_spec);
    let defer_shape = t.memo_ctx.committing
        && old_node.is_some_and(Node::deferred_offscreen)
        && t.memo_ctx.frozen_texts.is_none_or(|m| m.is_empty());
    if let Some(mode) = header.text_wrap
        && !header.in_secure
        && let Some(ts) = text.as_mut()
        && !ts.redacted
        && ts.explicit_text_wrap().is_none()
    {
        ts.set_text_wrap_mode(mode);
    }
    if text.as_deref().is_some_and(|t| t.cold.font_synthesis != header.font_synthesis)
        && let Some(t) = text.as_mut()
    {
        if header.font_synthesis.is_all() {
            if let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.font_synthesis = header.font_synthesis;
            }
        } else {
            t.cold.font_synthesis = header.font_synthesis;
        }
        t.clear_shape();
    }
    let mut m = prepare_text(
        text,
        input,
        old_text,
        scale,
        header.directed.then_some(header.flow),
        lang,
        header.in_secure,
        defer_shape,
    );
    let mut frozen_live_state = None;
    if let Some(frozen_map) = t.memo_ctx.frozen_texts
        && let Some(live_state) = crate::runtime::hooks::apply_frozen_in_flatten(
            frozen_map,
            header.path.as_str(),
            header.freeze_while_selected,
            header.in_secure,
            header.selection_off,
            header.inert,
            input.is_some(),
            t.memo_ctx.committing,
            scale,
            text,
        )
    {
        t.memo_ctx.frozen_applied += 1;
        frozen_live_state = Some(live_state);
        m = text_measure_key(text.as_deref(), None, scale);
    }
    (m.0, m.1, frozen_live_state)
}

#[cold]
#[inline(never)]
fn mirror_node(
    vis: &mut Visual,
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    pin: crate::el::Pin,
    has_text_gradient: bool,
) {
    crate::el::mirror_visual(vis, pin);
    if has_text_gradient
        && let Some(t) = text
        && let Some(grad) = t.cold.text_gradient.as_deref_mut()
    {
        grad.mirror_x();
    }
}

#[cold]
#[inline(never)]
fn resolve_pixel_aspect(vis: &Visual, st: &CompactStyle) -> Option<f32> {
    let pixels = vis.pixels.as_ref()?;
    if vis.pixels_wrap.is_some() || st.aspect_ratio().is_some() {
        return None;
    }
    let sz = st.size();
    (sz.width.is_auto() != sz.height.is_auto()).then(|| pixel_ratio(pixels))
}

#[cold]
#[inline(never)]
fn apply_picture_ratio(style: &mut CompactStyle, ratio: f32) -> Option<u64> {
    match picture_side(style) {
        Picture::Styled => {
            style.set_aspect_ratio(Some(ratio));
            None
        }
        Picture::Measured => Some(picture_key(ratio)),
    }
}

#[cold]
#[inline(never)]
fn resolve_scroll_x_child(el: &El) -> (ScrollXChild, bool) {
    let vertical = el.cold.scroll_axes.y();
    let total_children =
        el.cold.memo_ref().map_or(0, |b| b.children.children.len()) + el.children.len();
    if total_children == 1 {
        (ScrollXChild::Single { vertical }, true)
    } else {
        (ScrollXChild::Many { vertical }, !vertical)
    }
}

#[cold]
#[inline(never)]
fn resolve_live_size(
    live: &[crate::live::Bound],
    old_slot: Option<types::NodeSlot>,
    t: &FlattenTarget<'_, '_>,
) -> (Option<Dimension>, Option<Dimension>) {
    let mut live_w: Option<Dimension> = None;
    let mut live_h: Option<Dimension> = None;
    let old_node = t
        .memo_ctx
        .committing
        .then(|| old_slot.and_then(|s| t.tree.get_node(s)))
        .flatten();
    let prev_old = (!t.memo_ctx.lands).then_some(old_node).flatten();
    for b in live {
        let is_height = match b.property {
            crate::live::Property::Width => false,
            crate::live::Property::Height => true,
            _ => continue,
        };
        let has_prev = |old: &Node| {
            old.cold
                .get()
                .is_some_and(|oc| oc.live.iter().any(|pb| pb.same_identity(b)))
        };
        // Keep an in-flight smoothed spring's last laid-out Taffy length across unrelated commits
        // (and debug live_only checks) instead of jumping to its resting target.
        let dim = if b.is_auto_open() {
            Some(Dimension::auto())
        } else if b.enter.is_some_and(|a| !a.is_instant())
            && let Some(old) = prev_old.filter(|o| has_prev(o))
        {
            let sz = t.taffy.style(old.taffy).size();
            let cur = if is_height { sz.height } else { sz.width };
            if b.mode() == crate::live::Bound::MODE_AUTO_CLOSED && cur.is_auto() {
                let oh = types::NodeGeom {
                    layout: t.taffy,
                    overrides: Some(&t.tree.local_overrides),
                    exiting: None,
                    hidden: &t.tree.hidden_boxes,
                    origins: &[],
                    prev: true,
                }
                .h(old);
                super::live_size::sanitize_live_size(oh).map(length)
            } else {
                Some(cur)
            }
        } else if b.is_declarative()
            && b.peek_f32().is_some_and(f32::is_nan)
            && let Some(old) = old_node.filter(|o| has_prev(o))
        {
            let sz = t.taffy.style(old.taffy).size();
            Some(if is_height { sz.height } else { sz.width })
        } else {
            let raw = match t.memo_ctx.live_clock {
                Some((clock, now)) => Some(b.peek_f32_at(clock, now)),
                None => b.peek_f32(),
            };
            raw.and_then(super::live_size::sanitize_live_size)
                .map(length)
        };
        if is_height {
            live_h = dim;
        } else {
            live_w = dim;
        }
    }
    (live_w, live_h)
}

#[cold]
#[inline(never)]
fn contents_placeholder_style(parent_row: bool) -> CompactStyle {
    let mut s = CompactStyle::default();
    s.set_flex_direction(if parent_row { FlexDirection::Row } else { FlexDirection::Column });
    s.set_hidden(true);
    s
}

/// Pushes a completed child's layout slot onto `t.taffy`, or splices its descendants directly
/// when the child is an active `El::contents()` wrapper.
#[inline(always)]
pub(super) fn push_layout_child(t: &mut FlattenTarget<'_, '_>, done: DoneNode) {
    if !done.contents {
        t.taffy.push_child(done.slot);
    } else {
        push_contents_children_cold(t.tree, t.taffy, done.slot.0 as usize);
    }
}

/// Pushes `slot` onto `taffy`, or splices its descendants directly when `slot` is an active
/// `El::contents()` wrapper.
#[inline(always)]
pub(super) fn push_layout_slot(tree: &types::TreeState, taffy: &mut LayoutEngine, slot: SlotId) {
    let idx = slot.0 as usize;
    if !tree.node(idx).is_contents_active() {
        taffy.push_child(slot);
    } else {
        push_contents_children_cold(tree, taffy, idx);
    }
}

#[cold]
#[inline(never)]
fn push_contents_children_cold(
    tree: &types::TreeState,
    taffy: &mut LayoutEngine,
    slot: usize,
) {
    let mut stack: Vec<usize> = tree.children(slot).filter(|&c| tree.is_present(c)).collect();
    stack.reverse();
    while let Some(c) = stack.pop() {
        if tree.node(c).is_contents_active() {
            let start = stack.len();
            stack.extend(tree.children(c).filter(|&k| tree.is_present(k)));
            stack[start..].reverse();
        } else {
            taffy.push_child(SlotId(c as u32));
        }
    }
}

#[inline]
pub(super) fn node_is_reusable(n: &Node) -> bool {
    !n.is_secure()
        && !n.virtual_items()
        && n.handlers.get().is_none_or(|h| h.modal.is_none())
        && n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
            r.aspect_fit.is_none()
                && r.above.is_none()
                && r.portal.is_none()
                && !r.contents
                && (r.growth.is_none() || n.virtual_list())
        })
}

#[inline(never)]
fn finish_node(
    exit: NodeExit,
    memo_record: Option<MemoRecord>,
    new_children: &[types::NodeSlot],
    t: &mut FlattenTarget<'_, '_>,
) -> DoneNode {
    let NodeExit {
        id,
        slot,
        me,
        style,
        measure,
        secure_measure,
        child_mark,
        node_count,
        saved_path,
        prev_len,
        frozen_before,
        children_dirty,
        ..
    } = exit;
    if let Some(saved) = saved_path {
        *t.path_buf = saved;
    } else {
        t.path_buf.truncate(prev_len);
    }
    t.tree.replace_children(me, new_children, t.undo, t.delta);
    let force_measure_dirty = secure_measure
        || t.tree
            .node(me)
            .text_spec()
            .is_some_and(inline::has_auto_line_widgets);
    let (synced_slot, dirty) = t.taffy.sync_node_hinted(
        id.0,
        Some(slot),
        me as u32,
        style,
        measure,
        force_measure_dirty,
        child_mark,
        children_dirty,
    );
    debug_assert_eq!(synced_slot, slot);
    t.tree.node_mut(me).taffy = synced_slot;
    if let Some(rec) = memo_record {
        let needs_row_check =
            rec.list.is_some() || rec.built.is_some_and(|(_, expanded)| expanded);
        let rows_reusable = !needs_row_check
            || t.tree
                .walk_present_from(me)
                .all(|s| node_is_reusable(t.tree.node(s)));
        if rows_reusable && t.memo_ctx.frozen_applied == frozen_before {
            if let Some((built_id, _)) = rec.built {
                t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                    target: memo_reuse::FlatTarget::Memo(built_id),
                    root_slot: me,
                    sibling_roots: rune_core::SmallVec::new(),
                    node_count,
                    inherited: rec.inherited,
                    hover_within: rec.hover_within,
                });
            }
            if let Some(list_id) = rec.list {
                t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                    target: memo_reuse::FlatTarget::List(list_id),
                    root_slot: me,
                    sibling_roots: rune_core::SmallVec::new(),
                    node_count,
                    inherited: rec.inherited,
                    hover_within: rec.hover_within,
                });
            }
        }
    }
    let contents = t.tree.node(me).is_contents_active();
    let dirty = dirty || (contents && children_dirty);
    DoneNode { slot: synced_slot, dirty, count: node_count, reused: false, contents }
}
