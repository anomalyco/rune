//! Preserving paint epochs across view rebuilds for nodes that would paint identically.
//!
//! Flattening assigns every newly built `Node` a fresh `epoch`, which makes `PaintKeep` repaint
//! everything outside a reused `memo` on every commit. Comparing each rebuilt node with the
//! previous commit's node of the same `NodeId` and carrying the old `epoch` forward when every
//! field that affects paint or hit-testing matches lets `PaintKeep` copy unchanged chrome without
//! requiring manual `memo` wrappers.

use std::rc::Rc;

use super::*;

#[doc(hidden)] pub mod handler_eq;
#[doc(hidden)] pub mod text_eq;

use handler_eq::{same_focus, same_handlers};
use text_eq::same_text_spec;

#[inline]
fn opt_rc_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

#[inline]
fn opt_rc_addr_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => std::ptr::addr_eq(Rc::as_ptr(x), Rc::as_ptr(y)),
        _ => false,
    }
}

#[inline]
fn opt_box_eq<T: PartialEq>(a: &Option<Box<T>>, b: &Option<Box<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => **x == **y,
        _ => false,
    }
}

#[inline]
fn opt_f32_bits(a: Option<f32>, b: Option<f32>) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

fn same_node_rare(
    a: &crate::cold::Cold<crate::runtime::types::NodeRare>,
    b: &crate::cold::Cold<crate::runtime::types::NodeRare>,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.input.is_none() && a.live.is_empty() && a.retired_size_frac == 0 && a.live_placeholder.is_none();
    }
    let crate::runtime::types::NodeRare {
        custom_role, input, trace_name, trace_namespace, ride_bottom, live, retired_size_frac, run_layout,
        tabular_layout, live_text_seen, live_placeholder, looping, loop_times, frame_motion,
        opacity_motion, lead, transition_motion, transition_opacity_motion, enter_in_instant, mount_whole, modal_exempt,
        matched, matched_motion, above, above_boundary, portal, span_y_of, resolved_anchor,
        scroll_edges, wheel_scrolls, stick_bottom_stop, scroll_snap, sticky, growth, glide,
        pixel_aspect, aspect_fit, material, native_view, help_icons, help_cut_target,
        help_cut_rest, help_delay, help_anchor, large_content, data, retained_layer, window_drag, ime_purpose,
        motion_overflow: _, hover_within_overflow: _, lang_overflow: _, scroll_chrome,
        #[cfg(debug_assertions)]
        scroll_source: _,
    } = &**b;
    // Text inputs, live bindings, and latched LiveText placeholders never count as the same.
    a.input.is_none()
        && input.is_none()
        && a.live.is_empty()
        && live.is_empty()
        && a.retired_size_frac == 0
        && *retired_size_frac == 0
        && a.live_placeholder.is_none()
        && live_placeholder.is_none()
        && a.custom_role == *custom_role
        && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && a.ride_bottom == *ride_bottom
        && opt_rc_eq(&a.run_layout, run_layout)
        && opt_rc_eq(&a.tabular_layout, tabular_layout)
        && a.live_text_seen == *live_text_seen
        && opt_box_eq(&a.looping, looping)
        && a.loop_times == *loop_times
        && opt_box_eq(&a.frame_motion, frame_motion)
        && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead
        && opt_box_eq(&a.transition_motion, transition_motion)
        && opt_box_eq(&a.transition_opacity_motion, transition_opacity_motion)
        && a.enter_in_instant == *enter_in_instant
        && a.mount_whole == *mount_whole
        && a.modal_exempt == *modal_exempt
        && a.matched == *matched
        && opt_box_eq(&a.matched_motion, matched_motion)
        && a.above == *above
        && a.above_boundary == *above_boundary
        && opt_box_eq(&a.portal, portal)
        && a.span_y_of == *span_y_of
        && a.resolved_anchor == *resolved_anchor
        && a.scroll_edges == *scroll_edges
        && a.wheel_scrolls == *wheel_scrolls
        && a.stick_bottom_stop == *stick_bottom_stop
        && opt_box_eq(&a.scroll_snap, scroll_snap)
        && opt_box_eq(&a.sticky, sticky)
        && opt_box_eq(&a.growth, growth)
        && a.glide == *glide
        && opt_f32_bits(a.pixel_aspect, *pixel_aspect)
        && a.aspect_fit == *aspect_fit
        && a.material == *material
        && a.native_view == *native_view
        && a.help_icons == *help_icons
        && a.help_cut_target == *help_cut_target
        && a.help_cut_rest == *help_cut_rest
        && a.help_delay.map(f64::to_bits) == help_delay.map(f64::to_bits)
        && a.help_anchor == *help_anchor
        && opt_box_eq(&a.large_content, large_content)
        && crate::el::data::same_el_data(&a.data, data)
        && match (&a.retained_layer, retained_layer) {
            (Some(x), Some(y)) => x.same_bits(y),
            (None, None) => true,
            _ => false,
        }
        && a.window_drag == *window_drag
        && a.ime_purpose == *ime_purpose
        && opt_rc_addr_eq(&a.scroll_chrome, scroll_chrome)
}

fn same_node_cold(
    a: &crate::runtime::types::NodeColdSlot,
    b: &crate::runtime::types::NodeColdSlot,
) -> bool {
    if crate::runtime::types::NodeColdSlot::cold_ptr_eq(a, b) {
        return a.rare.get().is_none_or(|r| {
            r.input.is_none() && r.live.is_empty() && r.retired_size_frac == 0 && r.live_placeholder.is_none()
        });
    }
    let NodeCold {
        rare, elided, label, a11y, memo: _, help, focus, transition, static_scale, time_scale,
        scroll, scroll_axes, help_cut, help_open, help_side, trailing_space_on_double_click,
    } = &**b;
    a.elided == *elided
        && a.static_scale.to_bits() == static_scale.to_bits()
        && a.time_scale.to_bits() == time_scale.to_bits()
        && same_focus(&a.focus, focus)
        && a.label == *label
        && opt_box_eq(&a.transition, transition)
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && a.a11y == *a11y
        && a.help == *help
        && a.help_cut == *help_cut
        && a.help_side == *help_side
        && a.help_open == *help_open
        && a.trailing_space_on_double_click == *trailing_space_on_double_click
        && same_node_rare(&a.rare, rare)
}

fn same_node(
    old: &Node,
    new: &Node,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    released_layout: Option<apply_scratch::ReleasedLayoutId>,
    text: &TextSystem,
) -> bool {
    let Node {
        id, path: _, key,
        handlers, cold, vis,
        taffy: _, epoch: _, flags, parent_idx: _, role_tag, vis_flags,
        hover_within_idx: _, motion_idx: _, geom_flags: _, layout_flags, lang_idx: _,
    } = new;

    // Moved stubs and text inputs never count as unchanged.
    if old.is_moved_stub() || new.is_moved_stub() || old.input.is_some() || cold.input.is_some() {
        return false;
    }

    // Cheap scalar checks first to reject changed nodes without touching cold allocations.
    if old.id != *id
        || old.role_tag != *role_tag
        || !old.flags.same_for_epoch(*flags)
        || old.vis_flags != *vis_flags
        || !old.layout_flags.same_for_epoch(*layout_flags)
        || old_geom.w(old).to_bits() != new_geom.w(new).to_bits()
        || old_geom.h(old).to_bits() != new_geom.h(new).to_bits()
        || !types::inset_bits_eq(old_geom.inset(old), new_geom.inset(new))
        || old.text_epoch() != cold.text_ref().map_or(0, |t| t.epoch)
        || !old.same_motion(new)
        || !old.same_hover_within(new)
        || !old.same_lang(new)
        || old.key != *key
    {
        return false;
    }

    // Text layout identity: a rebuilt text matches when it shares the exact same live
    // `TextLayout::Single` `Rc` allocation (skipping `LayoutIds` hash probes) or kept the exact
    // same cached `LayoutId` / settled (non-waiting) `ParagraphLayout` id.
    let new_layout = cold.text_ref().and_then(|t| t.layout.as_ref());
    let same_layout = match (released_layout, old.text_layout(), new_layout) {
        (None, None, None) => true,
        (None, Some(TextLayout::Single(old_l)), Some(TextLayout::Single(new_l)))
            if Rc::ptr_eq(old_l, new_l) =>
        {
            true
        }
        (None, Some(TextLayout::Paragraphs(old_p)), Some(TextLayout::Paragraphs(new_p)))
            if !old_p.waiting() && !new_p.waiting() && old_p.id() == new_p.id() =>
        {
            true
        }
        _ => {
            let old_layout_id = released_layout.or_else(|| {
                old.text_layout().and_then(|layout| match layout {
                    TextLayout::Single(l) => Some(apply_scratch::ReleasedLayoutId::Single {
                        id: text.layout_id(l).and_then(std::num::NonZeroU64::new),
                        addr: std::ptr::from_ref(&**l).addr(),
                    }),
                    TextLayout::Paragraphs(p) if !p.waiting() => {
                        Some(apply_scratch::ReleasedLayoutId::Paragraphs(p.id()))
                    }
                    TextLayout::Paragraphs(_)
                    | TextLayout::Columns(_)
                    | TextLayout::Custom(_) => None,
                })
            });
            match new_layout {
                None => old_layout_id.is_none() && old.text_layout().is_none(),
                Some(TextLayout::Columns(_) | TextLayout::Custom(_)) => false,
                Some(TextLayout::Single(l)) => match old_layout_id {
                    Some(apply_scratch::ReleasedLayoutId::Single { id: Some(old_id), addr }) => {
                        std::ptr::from_ref(&**l).addr() == addr
                            && text.layout_id(l) == Some(old_id.get())
                    }
                    Some(apply_scratch::ReleasedLayoutId::Single { id: None, addr }) => {
                        !cold.text_ref().is_some_and(|t| t.spec.redacted)
                            && std::ptr::from_ref(&**l).addr() == addr
                            && text.layout_id(l).is_none()
                    }
                    _ => false,
                },
                Some(TextLayout::Paragraphs(p)) => {
                    !p.waiting()
                        && old_layout_id == Some(apply_scratch::ReleasedLayoutId::Paragraphs(p.id()))
                }
            }
        }
    };
    if !same_layout {
        return false;
    }

    let same_text = match (old.text(), cold.text_ref().map(|t| &t.spec)) {
        (None, None) => true,
        (Some(a), Some(b)) => same_text_spec(a, b),
        _ => false,
    };
    if !same_text {
        return false;
    }

    memo_reuse::same_visual(&old.vis, vis)
        && same_handlers(&old.handlers, handlers)
        && same_node_cold(&old.cold, cold)
}

#[inline]
fn is_line_widget_parent(n: &Node) -> bool {
    n.text().is_some_and(|t| !t.cold.line_widgets.is_empty())
}

/// Gives each rebuilt node in `nodes` the previous commit's `epoch` when its corresponding node in
/// `old_nodes` would paint and hit-test identically, skipping `same_path` reused memo spans whose
/// slots are either `moved_stub`s, unchanged-epoch clones, or inputs that never keep their epoch.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn preserve_unchanged_epochs(
    old_nodes: &[Node],
    nodes: &mut [Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
    node_index: &NodeIndex,
    released_layouts: &[(usize, NodeId, apply_scratch::ReleasedLayoutId)],
    text: &TextSystem,
) {
    debug_assert!(
        released_layouts.windows(2).all(|w| w[0].0 < w[1].0),
        "released_layouts must be strictly sorted by old node index",
    );
    let mut rel_cursor = 0usize;
    memo_reuse::for_each_outside_old_spans(old_nodes.len(), nodes.len(), reused, false, spans_scratch, |oi| {
        let old = &old_nodes[oi];
        if old.is_moved_stub() {
            return;
        }
        let ni = if nodes.get(oi).is_some_and(|n| n.id == old.id) {
            oi
        } else {
            let Some(&ni) = node_index.get(&old.id) else {
                return;
            };
            ni
        };
        if ni >= nodes.len() || nodes[ni].epoch == old.epoch {
            return;
        }
        // `register_node_hits` promotes direct children of a text node with `line_widgets` into
        // hit targets, so a child cannot keep its epoch if its parent toggled `line_widgets`.
        let new_lw = nodes[ni].parent().and_then(|p| nodes.get(p)).is_some_and(is_line_widget_parent);
        let old_lw = old.parent().and_then(|p| old_nodes.get(p)).is_some_and(|p| {
            if p.is_moved_stub() {
                new_lw
            } else {
                is_line_widget_parent(p)
            }
        });
        if old_lw != new_lw {
            return;
        }
        while rel_cursor < released_layouts.len() && released_layouts[rel_cursor].0 < oi {
            rel_cursor += 1;
        }
        let released = released_layouts
            .get(rel_cursor)
            .filter(|&&(idx, id, _)| idx == oi && id == old.id)
            .map(|&(_, _, lid)| lid);
        if same_node(old, &nodes[ni], old_geom, new_geom, released, text) {
            nodes[ni].epoch = old.epoch;
            nodes[ni].clear_repainted();
        }
    });
}

/// Like [`preserve_unchanged_epochs`] for a same-size in-place retained splice whose replaced
/// old nodes for `start..start + old_slice.len()` live in `old_slice`.
#[doc(hidden)]
pub fn preserve_unchanged_epochs_slice(
    old_slice: &[Node],
    start: usize,
    nodes: &mut [Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    text: &TextSystem,
) {
    let end = start + old_slice.len();
    for (k, old) in old_slice.iter().enumerate() {
        if old.is_moved_stub() {
            continue;
        }
        let ni = start + k;
        if ni >= nodes.len() || nodes[ni].epoch == old.epoch {
            continue;
        }
        let new_lw = nodes[ni]
            .parent()
            .and_then(|p| nodes.get(p))
            .is_some_and(is_line_widget_parent);
        let old_lw = old.parent().is_some_and(|p| {
            if p >= start && p < end {
                let op = &old_slice[p - start];
                if op.is_moved_stub() {
                    new_lw
                } else {
                    is_line_widget_parent(op)
                }
            } else {
                nodes.get(p).is_some_and(is_line_widget_parent)
            }
        });
        if old_lw != new_lw {
            continue;
        }
        if same_node(old, &nodes[ni], old_geom, new_geom, None, text) {
            nodes[ni].epoch = old.epoch;
            nodes[ni].clear_repainted();
        }
    }
}
