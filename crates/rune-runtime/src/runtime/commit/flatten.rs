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
    ChildEnv, ColdMeta, FlattenEl, Picture, ScrollXChild, StyleBuf, apply_scroll_x_child,
    merge_path_handlers, picture_key, picture_side,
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
    old_taffy: Option<SlotId>,
    me: usize,
    #[doc(hidden)] pub style: CompactStyle,
    measure: Option<u64>,
    secure_measure: bool,
    has_memo_record: bool,
    children_dirty: bool,
    child_mark: usize,
    saved_path: Option<String>,
    prev_len: usize,
    frozen_before: usize,
    #[doc(hidden)] pub env: ChildEnv,
    child_count: usize,
    extra_children: Vec<El>,
}

enum NodeOutcome<K> {
    Done((SlotId, bool)),
    Continue(NodeExit, Option<MemoRecord>, K, Option<crate::memo::BuiltRc>),
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn flatten_node<E: FlattenEl>(
    el: E,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    match enter_node(el, at, t) {
        NodeOutcome::Done(res) => res,
        NodeOutcome::Continue(exit, memo_record, children, retained) => {
            E::drive_children(exit, memo_record, children, retained, t)
        }
    }
}

#[inline(never)]
fn enter_node<E: FlattenEl>(
    mut el: E,
    at: Place,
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
        old_idx,
        trace_namespace,
        memo,
        lang_overflow,
        lang,
        mirror,
        mirror_shadows,
        header,
    } = match enter::enter_node_prefix(el.as_el(), at, t) {
        Ok(state) => state,
        Err(done) => return NodeOutcome::Done(done),
    };
    let mut frozen_live_state: Option<(Option<Box<types::LivePlaceholder>>, Option<u128>)> = None;
    let (mut s, mut input) = el.new_scratch(header.in_secure);
    if let Some(sx) = parent_sx {
        apply_scroll_x_child(el.style_mut(&mut s), sx);
    }
    if header.inherited_whole_rows && el.as_el().cold.growth.is_some() {
        let st = el.style(&s);
        if !st.whole_rows() && !st.no_whole_rows()
            && st.display() == Display::Flex
            && st.flex_direction() == FlexDirection::Column
            && st.flex_wrap() == FlexWrap::NoWrap
        {
            el.style_mut(&mut s).set_whole_rows();
        }
    }
    let demoted = input.is_some() && { let nc = el.as_el().handlers.cursor.is_none(); demote_input::try_demote(&mut input, el.text_mut(&mut s), nc, header.in_secure) };
    let (measure, secure_measure) = {
        let text = el.text_mut(&mut s);
        if text.is_some() {
            let old_text = old_idx
                .map(|oi| &t.memo_ctx.old_nodes[oi])
                .filter(|old| old.input.is_none())
                .and_then(Node::text_spec);
            let defer_shape = t.memo_ctx.committing
                && old_idx.is_some_and(|oi| t.memo_ctx.old_nodes[oi].deferred_offscreen())
                && t.memo_ctx.frozen_texts.is_none_or(|m| m.is_empty());
            let mut m = prepare_text(
                text,
                input.as_deref(),
                old_text,
                scale,
                header.directed.then_some(header.flow), lang, header.in_secure, defer_shape,
            );
            if let Some(frozen_map) = t.memo_ctx.frozen_texts
                && let Some(live_state) =
                    crate::runtime::hooks::apply_frozen_in_flatten(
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
            m
        } else {
            (None, false)
        }
    };
    if t.memo_ctx.foreground.is_some() {
        let (text_m, vis_m) = el.text_and_vis_mut(&mut s);
        take_foreground(text_m, input.as_deref_mut(), vis_m, t.memo_ctx.foreground);
    }
    if let Some(link) = el.vis(&s).cold.get().and_then(|v| v.shape_builder.as_deref()).and_then(crate::runtime::hooks::mount_shape_link) {
        el.vis_mut(&mut s).cold_mut().shape_builder = Some(link);
    }
    if el.vis(&s).border_layout {
        let (style, vis) = el.style_mut_and_vis(&mut s);
        device::border(style, vis, scale);
    }
    if let Some(metrics) = el.as_el().cold.list_disc {
        device::disc(el.style_mut(&mut s), metrics, scale);
    }
    if mirror {
        crate::el::mirror_visual(el.vis_mut(&mut s), header.pin);
        if el
            .as_el()
            .text
            .as_deref()
            .is_some_and(TextSpec::has_text_gradient)
            && let Some(t) = el.text_mut(&mut s)
            && let Some(grad) = t.cold.text_gradient.as_deref_mut()
        {
            grad.mirror_x();
        }
    }
    let (hover_within_idx, hover_within_overflow) = inherit_hover_within(
        el.vis(&s),
        el.as_el().cold.above.as_ref(),
        parent,
        t.nodes,
        t.memo_ctx.tables,
    );
    let pixel_aspect = el
        .vis(&s)
        .pixels
        .as_ref()
        .filter(|_| {
            el.vis(&s).pixels_wrap.is_none() && {
                let st = el.style(&s);
                let sz = st.size();
                st.aspect_ratio().is_none() && sz.width.is_auto() != sz.height.is_auto()
            }
        })
        .map(pixel_ratio);
    let picture = pixel_aspect
        .filter(|&r| r > 0.0)
        .map(|ratio| (ratio, picture_side(el.style_mut(&mut s))));
    if let Some((ratio, Picture::Styled)) = picture {
        el.style_mut(&mut s).set_aspect_ratio(Some(ratio));
    }
    let measure = measure.or(picture
        .filter(|p| p.1 == Picture::Measured)
        .map(|p| picture_key(p.0)));
    let aspect_fit = {
        let af = el.as_el().cold.aspect_fit;
        (af > 0.0).then(|| {
            let room = fit_room(el.style(&s), parent_row);
            Box::new((af, el.replace_style(&mut s, room)))
        })
    };
    let child_sx = {
        let r = el.as_el();
        let c = &*r.cold;
        if c.scroll.is_some() && c.scroll_axes.x() {
            let scroll_axes = c.scroll_axes;
            let total_children =
                r.cold.memo_ref().map_or(0, |b| b.children.children.len()) + r.children.len();
            if total_children == 1 {
                el.style_mut(&mut s).set_flex_direction(FlexDirection::Row);
                Some(ScrollXChild::Single {
                    vertical: scroll_axes.y(),
                })
            } else {
                if !scroll_axes.y() {
                    el.style_mut(&mut s).set_flex_direction(FlexDirection::Row);
                }
                Some(ScrollXChild::Many {
                    vertical: scroll_axes.y(),
                })
            }
        } else {
            None
        }
    };
    let el_r = el.as_el();
    let (role_tag, clear_ro) = demote_input::demoted_role(el_r.role, demoted);
    let custom_role = (role_tag == crate::el::RoleTag::CUSTOM).then(|| el_r.role_name());
    let vis_flags = el_r.vis_flags;
    let static_scale = el_r.scale;
    let time_scale = el_r.cold.time_scale;
    let option_as_alt = el_r.cold.option_as_alt;
    let ime_purpose = el_r.cold.ime_purpose;
    let window_drag = el_r.window_drag_mode();
    let virtual_list = el_r.cold.virtual_estimate.is_some();
    let virtual_items = el_r.cold.virtual_items.is_some();
    let mut focus = el_r.cold.focus.clone();
    if (focus.disabled || focus.opt_out) && (focus.enabled || !focus.opt_out) {
        let f = &mut *focus;
        f.enabled = false;
        f.opt_out = true;
    }
    let on_path = el_r.cold.get().and_then(|c| c.on_path.clone());
    let child_count = if on_path.is_some() {
        el_r.cold
            .memo_ref()
            .map_or(0, |b| b.children.children.len())
            + el_r.children.len()
    } else {
        0
    };
    if parent.is_some()
        && let Some(c) = el.as_el().cold.get()
        && !c.live.is_empty()
    {
        let mut live_w: Option<Dimension> = None;
        let mut live_h: Option<Dimension> = None;
        let old_node = t
            .memo_ctx
            .committing
            .then(|| old_idx.map(|oi| &t.memo_ctx.old_nodes[oi]))
            .flatten();
        let prev_old = (!t.memo_ctx.lands).then_some(old_node).flatten();
        for b in &c.live {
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
                    let oh = types::NodeGeom { layout: t.taffy, overrides: t.memo_ctx.prev_overrides, exiting: None, hidden: t.memo_ctx.hidden_boxes, origins: &[], prev: true }.h(old);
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
        && on_path.is_none()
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
    let (key, mut handlers, mut text, vis, cold, style, children) = el.finish(s);
    if header.selection_off {
        crate::el::apply_selection_off(&mut text, &mut handlers);
    }
    let (mut extra_children, scroll_chrome) = if let Some(bind) = on_path {
        let mut patch = crate::el::PathBind::default();
        bind(&header.path, &mut patch);
        merge_path_handlers(&mut handlers, &mut patch);
        (patch.children, patch.scroll_chrome)
    } else {
        (Vec::new(), None)
    };
    if extra_children.len() > 1 {
        extra_children.reverse();
    }
    let (motion_idx, motion_overflow) = t.memo_ctx.tables.intern_motion(header.motion);
    let allow_cold_recycle = !header.in_secure
        && input.as_deref().is_none_or(|i| !i.secure && !i.edit.is_secure())
        && text.as_deref().is_none_or(|t| !types::node_pack::text_is_secure(t));
    let mut cold = if E::cold_is_empty(&cold)
        && custom_role.is_none()
        && trace_namespace.is_none()
        && memo.is_none()
        && window_drag == crate::el::WindowDrag::None
        && ime_purpose == crate::ImePurpose::Normal
        && motion_overflow.is_none() && hover_within_overflow.is_none() && lang_overflow.is_none()
        && pixel_aspect.is_none()
        && aspect_fit.is_none()
        && input.is_none()
        && scroll_chrome.is_none()
        && focus.is_empty()
        && static_scale.to_bits() == 1.0f32.to_bits()
        && time_scale.to_bits() == 1.0f32.to_bits()
    {
        crate::cold::Cold::default()
    } else {
        E::pack_cold(
            cold,
            ColdMeta {
                custom_role,
                trace_namespace,
                memo,
                window_drag,
                ime_purpose,
                motion_overflow, hover_within_overflow, lang_overflow,
                mirror,
                mirror_shadows,
                pixel_aspect,
                aspect_fit,
                input,
                focus,
                static_scale,
                time_scale,
                scroll_chrome,
            },
            allow_cold_recycle,
        )
    };
    if clear_ro { demote_input::clear_cold_read_only(&mut cold); }
    let exit = enter::push_flattened_node(
        enter::PushNode {
            header,
            parent,
            key,
            handlers,
            text,
            vis,
            cold,
            style: style.into_owned(),
            role_tag,
            vis_flags,
            option_as_alt,
            virtual_list,
            virtual_items,
            hover_within_idx,
            motion_idx,
            measure,
            secure_measure,
            frozen_live_state,
            child_sx,
            child_count,
            extra_children,
        },
        t,
    );
    if E::children_is_empty(&children) && exit.extra_children.is_empty() {
        E::recycle_empty_children(children);
        return NodeOutcome::Done(finish_node(exit, memo_record, t));
    }
    NodeOutcome::Continue(exit, memo_record, children, retained_siblings_built)
}

#[inline(never)]
fn finish_node(
    exit: NodeExit,
    memo_record: Option<MemoRecord>,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    let NodeExit {
        id,
        old_taffy,
        me,
        style,
        measure,
        secure_measure,
        child_mark,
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
    let force_measure_dirty = secure_measure
        || t.nodes[me]
            .text_spec()
            .is_some_and(inline::has_auto_line_widgets);
    let (slot, dirty) = t.taffy.sync_node_hinted(
        id.0,
        old_taffy,
        me as u32,
        style,
        measure,
        force_measure_dirty,
        child_mark,
        children_dirty,
    );
    t.nodes[me].taffy = slot;
    if let Some(rec) = memo_record {
        let needs_row_check =
            rec.list.is_some() || rec.built.is_some_and(|(_, expanded)| expanded);
        let rows_reusable = !needs_row_check || memo_reuse::nodes_reusable(&t.nodes[me..]);
        if rows_reusable && t.memo_ctx.frozen_applied == frozen_before {
            if let Some((built_id, _)) = rec.built {
                t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                    target: memo_reuse::FlatTarget::Memo(built_id),
                    start: me,
                    len: t.nodes.len() - me,
                    inherited: rec.inherited,
                    hover_within: rec.hover_within,
                });
            }
            if let Some(list_id) = rec.list {
                t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                    target: memo_reuse::FlatTarget::List(list_id),
                    start: me,
                    len: t.nodes.len() - me,
                    inherited: rec.inherited,
                    hover_within: rec.hover_within,
                });
            }
        }
    }
    (slot, dirty)
}
