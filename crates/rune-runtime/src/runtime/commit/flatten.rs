use crate::el::ElFlags;

use super::*;

#[doc(hidden)] pub mod cold;
#[doc(hidden)] pub mod demote_input;
#[doc(hidden)] pub mod iter;
#[doc(hidden)] pub mod node_prep;
#[doc(hidden)] pub mod plain_reuse;
#[doc(hidden)] pub mod source;
#[doc(hidden)] pub mod text_prep;

use cold::{pack_cold_owned, pack_cold_ref};
use node_prep::{inherit_hover_within, inherit_lang, resolve_path_and_id, take_foreground};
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
        index,
        motion,
        in_row,
        parent_row,
        parent_sx,
    } = at;
    let scale = t.scale;
    let el_ref = el.as_el();
    let sx_eligible = el_ref.cold.list_disc.is_none()
        && el_ref.vis.pixels.is_none()
        && el_ref.cold.live.is_empty();
    let can_memo_sx = parent_sx.is_none() || sx_eligible;
    let sx_expect = sx_eligible.then(|| match parent_sx {
        None => memo_reuse::ScrollXRootExpect::from_style(&el_ref.style),
        Some(sx) => {
            let mut st = el_ref.style.clone();
            apply_scroll_x_child(&mut st, sx);
            memo_reuse::ScrollXRootExpect::from_style(&st)
        }
    });
    if can_memo_sx
        && let Some((slot, dirty)) = memo_reuse::try_reuse_memo(
            el_ref,
            parent,
            t.path_buf,
            index,
            motion,
            in_row,
            scale,
            sx_expect,
            t.taffy,
            t.nodes,
            t.memo_ctx,
        )
    {
        return NodeOutcome::Done((slot, dirty));
    }
    if let crate::el::VirtualFlat::Reuse(list_id) = el_ref.cold.virtual_flat {
        if can_memo_sx
            && let Some((slot, dirty)) = memo_reuse::try_reuse_virtual_list(
                el_ref,
                list_id.get(),
                parent,
                t.path_buf,
                index,
                motion,
                in_row,
                scale,
                sx_expect,
                t.taffy,
                t.nodes,
                t.memo_ctx,
            )
        {
            return NodeOutcome::Done((slot, dirty));
        }
        t.memo_ctx.missed_virtual_memo = true;
    }
    if el_ref.flags.has(ElFlags::HAS_VIRTUAL) && el_ref.cold.has_memo() {
        t.memo_ctx.missed_virtual_memo = true;
    }
    let memo_record = if can_memo_sx {
        let built_pair = el_ref
            .memo_built()
            .filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, false))
            .map(|b| (b.id, false))
            .or_else(|| {
                el_ref
                    .cold
                    .expanded_memo
                    .as_ref()
                    .filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, true))
                    .map(|b| (b.id, true))
            });
        let list_id = match el_ref.cold.virtual_flat {
            crate::el::VirtualFlat::Record(id) => Some(id.get()),
            _ => None,
        };
        (built_pair.is_some() || list_id.is_some()).then(|| {
            let (inherited, hover_within) = memo_reuse::inherited_for(
                parent,
                t.nodes,
                t.memo_ctx.tables,
                motion,
                in_row,
                scale,
                t.memo_ctx.foreground,
            );
            MemoRecord { built: built_pair, list: list_id, inherited, hover_within }
        })
    } else {
        None
    };
    let portal_meta = el_ref
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.meta.as_ref());
    let prev_len = t.path_buf.len();
    let saved_path = if let Some(meta) = portal_meta {
        let saved = std::mem::take(t.path_buf);
        super::path::push_portal_root(
            t.path_buf,
            &meta.owner_path,
            meta.slot,
            el_ref.key.as_deref(),
        );
        Some(saved)
    } else {
        push_segment(t.path_buf, el_ref.key.as_deref(), index);
        None
    };
    let me = t.nodes.len();
    let (path, id, old_idx) = resolve_path_and_id(t.path_buf, t.memo_ctx);
    let old_taffy = old_idx.map(|oi| t.memo_ctx.old_nodes[oi].taffy);
    let motion = el_ref
        .cold
        .motion
        .or_else(|| portal_meta.and_then(|m| m.owner_motion))
        .unwrap_or(motion);
    let parent_is_stack = parent.is_some_and(|p| t.nodes[p].growth.is_some());
    let flags = el_ref.flags;
    let animate_layout = flags.has(ElFlags::ANIMATE_LAYOUT);
    let in_row = if (el_ref.cold.above.is_some() || portal_meta.is_some())
        && (animate_layout || in_row == RowLayout::Horizontal)
    {
        RowLayout::Free
    } else if animate_layout && in_row == RowLayout::Snaps {
        RowLayout::Horizontal
    } else {
        in_row
    };
    let animated_changes = el_ref.cold.animated_changes;
    let width_leads = el_ref.cold.width_leads;
    let instant_changes = flags.has(ElFlags::INSTANT_CHANGES)
        || ((portal_meta.is_some_and(crate::el::PortalMeta::owner_instant_changes)
            || parent.is_some_and(|p| t.nodes[p].instant_changes()))
            && !animated_changes);
    let instant_entrances = el_ref.cold.instant_entrances
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_instant_entrances)
        || parent.is_some_and(|p| t.nodes[p].instant_entrances());
    let trace_namespace = el_ref
        .cold
        .trace_namespace
        .or_else(|| portal_meta.and_then(|m| m.owner_trace_namespace.as_deref().copied()))
        .or_else(|| parent.and_then(|p| t.nodes[p].trace_namespace));
    let memo = el_ref
        .cold
        .memo_ref()
        .and_then(|b| b.identity.clone())
        .or_else(|| {
            el_ref.cold.get().and_then(|c| {
                c.expanded_memo
                    .as_ref()
                    .and_then(|b| b.identity.clone())
                    .or_else(|| c.memo_identity.clone())
            })
        });
    let parent_flow = match portal_meta {
        Some(m) if m.owner_directed() => m.owner_flow,
        _ => parent.map_or(crate::el::Flow::Ltr, |p| t.nodes[p].flow()),
    };
    let (flow, dir_effect) =
        crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el_ref));
    let directed = flags.dir().is_some()
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_directed)
        || parent.is_some_and(|p| t.nodes[p].directed());
    let hidden = el_ref.style.is_hidden()
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_hidden)
        || parent.is_some_and(|p| t.nodes[p].hidden());
    let inert = hidden
        || flags.has(ElFlags::INERT)
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_inert)
        || parent.is_some_and(|p| t.nodes[p].inert());
    let selection_off = crate::el::selection_off(
        el_ref.cold.selection_enabled,
        portal_meta.is_some_and(crate::el::PortalMeta::owner_selection_off)
            || parent.is_some_and(|p| t.nodes[p].selection_off()),
    );
    let el_is_secure =
        el_ref.cold.get().is_some_and(|c| {
            c.a11y.secure || c.input.as_deref().is_some_and(|i| i.edit.is_secure())
        }) || el_ref.text.as_deref().is_some_and(|t| t.redacted);
    let in_secure = el_is_secure
        || portal_meta.is_some_and(crate::el::PortalMeta::owner_in_secure)
        || parent.is_some_and(|p| t.nodes[p].in_secure() || t.nodes[p].is_secure());
    let (lang_idx, lang_overflow, lang) = if in_secure { (types::NodeTables::NO_LANG, None, None) } else { inherit_lang(el_ref, portal_meta, parent, t.nodes, t.memo_ctx.tables) };
    let freeze_while_selected = !in_secure
        && crate::el::freeze_selected(
            el_ref.cold.freeze_while_selected,
            portal_meta.is_some_and(crate::el::PortalMeta::owner_freeze_while_selected)
                || parent.is_some_and(|p| t.nodes[p].freeze_while_selected()),
        );
    let inherited_whole_rows = el_ref.cold.above.is_none()
        && portal_meta.is_none()
        && el_ref.cold.scroll.is_none()
        && parent.is_some_and(|p| t.nodes[p].in_whole_rows());
    let mirror = dir_effect == crate::el::DirEffect::Mirror;
    let pin = crate::el::Pin::of(el_ref);
    let mirror_shadows = mirror && pin == crate::el::Pin::Flowing;
    let frozen_before = t.memo_ctx.frozen_applied;
    let mut frozen_live_state: Option<(Option<Box<types::LivePlaceholder>>, Option<u128>)> = None;
    let (mut s, mut input) = el.new_scratch();
    if let Some(sx) = parent_sx {
        apply_scroll_x_child(el.style_mut(&mut s), sx);
    }
    if inherited_whole_rows && el.as_el().cold.growth.is_some() {
        let st = el.style(&s);
        if !st.whole_rows()
            && st.display() == Display::Flex
            && st.flex_direction() == FlexDirection::Column
            && st.flex_wrap() == FlexWrap::NoWrap
        {
            el.style_mut(&mut s).set_whole_rows();
        }
    }
    let demoted = input.is_some() && { let nc = el.as_el().handlers.cursor.is_none(); demote_input::try_demote(&mut input, el.text_mut(&mut s), nc, in_secure) };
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
                directed.then_some(flow), lang, in_secure, defer_shape,
            );
            if let Some(frozen_map) = t.memo_ctx.frozen_texts
                && let Some(live_state) =
                    crate::runtime::hooks::apply_frozen_in_flatten(
                        frozen_map,
                        path.as_str(),
                        freeze_while_selected,
                        in_secure,
                        selection_off,
                        inert,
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
        crate::el::mirror_visual(el.vis_mut(&mut s), pin);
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
                    super::live_size::sanitize_live_size(old.local.h).map(length)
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
    if selection_off {
        crate::el::apply_selection_off(&mut text, &mut handlers);
    }
    let (mut extra_children, scroll_chrome) = if let Some(bind) = on_path {
        let mut patch = crate::el::PathBind::default();
        bind(&path, &mut patch);
        merge_path_handlers(&mut handlers, &mut patch);
        (patch.children, patch.scroll_chrome)
    } else {
        (Vec::new(), None)
    };
    if extra_children.len() > 1 {
        extra_children.reverse();
    }
    let in_flow = {
        let st = style.as_ref();
        !matches!(st.position(), Position::Absolute | Position::Fixed)
            && st.display() != Display::None
    };
    let in_whole_rows = inherited_whole_rows || style.as_ref().whole_rows_column();
    let layout_flags = types::NodeLayoutFlags::from_style(style.as_ref());
    let (motion_idx, motion_overflow) = t.memo_ctx.tables.intern_motion(motion);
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
        )
    };
    if clear_ro { demote_input::clear_cold_read_only(&mut cold); }
    let mut node_flags = types::NodeFlags::default();
    node_flags.set_in_row(in_row);
    node_flags.set(types::NodeFlags::WIDTH_LEADS, width_leads);
    node_flags.set(types::NodeFlags::INSTANT_CHANGES, instant_changes);
    node_flags.set(types::NodeFlags::ANIMATED_CHANGES, animated_changes);
    node_flags.set(types::NodeFlags::INSTANT_ENTRANCES, instant_entrances);
    node_flags.set(types::NodeFlags::STREAMING, flags.has(ElFlags::STREAMING));
    node_flags.set(types::NodeFlags::WHOLE, flags.has(ElFlags::WHOLE));
    node_flags.set(types::NodeFlags::DIRECTED, directed);
    node_flags.set_pin(pin);
    node_flags.set(
        types::NodeFlags::VIRTUAL_MOUNT,
        flags.has(ElFlags::VIRTUAL_MOUNT),
    );
    node_flags.set(types::NodeFlags::VIRTUAL_LIST, virtual_list);
    node_flags.set(types::NodeFlags::VIRTUAL_ITEMS, virtual_items);
    node_flags.set(
        types::NodeFlags::SELECTION_GROUP,
        flags.has(ElFlags::SELECTION_GROUP),
    );
    node_flags.set(types::NodeFlags::HIDDEN, hidden);
    node_flags.set(types::NodeFlags::INERT, inert);
    node_flags.set_flow(flow);
    node_flags.set(types::NodeFlags::IN_WHOLE_ROWS, in_whole_rows);
    node_flags.set(types::NodeFlags::IME_CURSOR, flags.has(ElFlags::IME_CURSOR));
    node_flags.set_ime_option_as_alt(option_as_alt);
    node_flags.set(types::NodeFlags::SELECTION_OFF, selection_off);
    node_flags.set(types::NodeFlags::IN_FLOW, in_flow);
    node_flags.set(types::NodeFlags::REBUILT, true);
    node_flags.set(types::NodeFlags::REPAINTED, true);
    node_flags.set(
        types::NodeFlags::FREEZE_WHILE_SELECTED,
        freeze_while_selected,
    );
    node_flags.set(types::NodeFlags::IN_SECURE, in_secure);
    types::reserve_quarter_octave(t.nodes, 1);
    t.nodes.push(Node {
        id,
        path,
        key,
        handlers,
        cold: types::NodeColdSlot::from_parts(text.map(types::NodeText::new), cold),
        vis,
        target: [0.0; 4],
        local: MRect::ZERO,
        taffy: SlotId(0),
        epoch: crate::runtime::paint::state::next_epoch(),
        flags: node_flags,
        parent_idx: types::ParentIdx::from_option(parent),
        role_tag,
        vis_flags,
        hover_within_idx, motion_idx, inset_idx: types::NodeTables::ZERO_INSET, layout_flags, lang_idx,
    });
    if let Some((live_placeholder, live_text_seen)) = frozen_live_state
        && (live_placeholder.is_some() || live_text_seen.is_some())
    {
        let rare = t.nodes[me].cold_mut().rare_mut();
        rare.live_placeholder = live_placeholder;
        rare.live_text_seen = live_text_seen;
    }
    if t.nodes[me].focus.caret_browsing
        && !t.nodes[me].focus.opt_out
        && !selection_off
        && t.nodes[me].input.is_none()
        && (t.nodes[me].selection_group()
            || t.nodes[me]
                .text()
                .is_some_and(|t| t.selectable && !t.redacted))
    {
        t.nodes[me].cold_mut().focus.enabled = true;
    }
    let child_in_row = match in_row {
        RowLayout::Free if parent_is_stack => {
            if animate_layout {
                RowLayout::Horizontal
            } else {
                RowLayout::Snaps
            }
        }
        r => r,
    };
    let row = matches!(
        style.as_ref().flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let attach_taffy = t.nodes[me].text().is_none_or(|t| {
        t.cold.inline_boxes.is_empty()
            && t.cold.trailing_last_line.is_none()
            && t.cold.line_widgets.is_empty()
    });
    let child_mark = t.taffy.begin_children();
    let env = ChildEnv {
        me,
        motion,
        in_row: child_in_row,
        row,
        sx: child_sx,
        attach_taffy,
    };
    let exit = NodeExit {
        id,
        old_taffy,
        me,
        style: style.into_owned(),
        measure,
        secure_measure,
        has_memo_record: false,
        children_dirty: false,
        child_mark,
        saved_path,
        prev_len,
        frozen_before,
        env,
        child_count,
        extra_children,
    };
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
