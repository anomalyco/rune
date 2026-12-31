//! Preserving paint epochs across view rebuilds for nodes that would paint identically.
//!
//! Flattening assigns every newly built `Node` a fresh `epoch`, which makes `PaintKeep` repaint
//! everything outside a reused `memo` on every commit. Comparing each rebuilt node with the
//! previous commit's node of the same `NodeId` and carrying the old `epoch` forward when every
//! field that affects paint or hit-testing matches lets `PaintKeep` copy unchanged chrome without
//! requiring manual `memo` wrappers.

use std::rc::Rc;

use super::*;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_map, map_cap_bytes, rest_slot, take_slot,
    trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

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
    allow_live: bool,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return if allow_live {
            a.input.as_deref().is_none_or(|i| !i.edit.focused)
        } else {
            a.input.is_none() && a.live.is_empty() && a.retired_size_frac == 0 && a.live_placeholder.is_none()
        };
    }
    let crate::runtime::types::NodeRare {
        custom_role, input, trace_name, trace_namespace, text_wrap, ride_bottom, live, retired_size_frac, run_layout,
        tabular_layout, live_text_seen, live_placeholder, looping, loop_times, frame_motion,
        opacity_motion, lead, transition_motion, transition_opacity_motion, enter_in_instant, opacity_in_unprompted, mount_whole, modal_exempt, contents,
        matched, matched_motion, above, above_boundary, portal, span_y_of, resolved_anchor,
        scroll_edges, wheel_scrolls, stick_bottom_stop, maintain_visible, scroll_snap, scroll_physics, key_scroll, focus_reveal, sticky, growth, glide,
        pixel_aspect, aspect_fit, material, native_view, help_icons, help_cut_target,
        help_cut_rest, help_delay, help_anchor, large_content, data, window_drag, ime_purpose, private_input,
        motion_overflow: _, hover_within_overflow: _, lang_overflow: _, font_synthesis, calibrate_baseline, scroll_chrome,
        #[cfg(debug_assertions)]
        scroll_source: _,
    } = &**b;
    // For paint epochs, text inputs, live bindings, and latched LiveText placeholders never count
    // as the same; the debug no-op rebuild check allows live bindings and unchanged unfocused inputs.
    let same_dynamic = if allow_live {
        let same_input = match (a.input.as_deref(), input.as_deref()) {
            (None, None) => true,
            (Some(x), Some(y)) => {
                !x.edit.focused
                    && !y.edit.focused
                    && x.edit.text == y.edit.text
                    && x.edit.anchor == y.edit.anchor
                    && x.edit.focus == y.edit.focus
            }
            _ => false,
        };
        same_input
            && a.live.len() == live.len()
            && a.retired_size_frac == *retired_size_frac
            && a.live_placeholder.is_some() == live_placeholder.is_some()
    } else {
        a.input.is_none()
            && input.is_none()
            && a.live.is_empty()
            && live.is_empty()
            && a.retired_size_frac == 0
            && *retired_size_frac == 0
            && a.live_placeholder.is_none()
            && live_placeholder.is_none()
    };
    same_dynamic
        && a.custom_role == *custom_role
        && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && a.text_wrap == *text_wrap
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
        && a.opacity_in_unprompted == *opacity_in_unprompted
        && a.mount_whole == *mount_whole
        && a.modal_exempt == *modal_exempt
        && a.contents == *contents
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
        && a.maintain_visible == *maintain_visible
        && opt_box_eq(&a.scroll_snap, scroll_snap)
        && a.scroll_physics == *scroll_physics
        && a.key_scroll == *key_scroll
        && a.focus_reveal == *focus_reveal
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
        && a.window_drag == *window_drag
        && a.ime_purpose == *ime_purpose
        && a.private_input == *private_input
        && a.font_synthesis == *font_synthesis
        && a.calibrate_baseline == *calibrate_baseline
        && opt_rc_addr_eq(&a.scroll_chrome, scroll_chrome)
}

fn same_node_cold(
    a: &crate::runtime::types::NodeColdSlot,
    b: &crate::runtime::types::NodeColdSlot,
    allow_live: bool,
) -> bool {
    if crate::runtime::types::NodeColdSlot::cold_ptr_eq(a, b) {
        return a.rare.get().is_none_or(|r| {
            if allow_live {
                r.input.as_deref().is_none_or(|i| !i.edit.focused)
            } else {
                r.input.is_none() && r.live.is_empty() && r.retired_size_frac == 0 && r.live_placeholder.is_none()
            }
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
        && same_node_rare(&a.rare, rare, allow_live)
}

fn same_node(
    old: &Node,
    new: &Node,
    old_view: &types::OldTreeView<'_>,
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

    // Text inputs never count as unchanged.
    if old.input.is_some() || cold.input.is_some() {
        return false;
    }

    let (old_w, old_h) = old_geom.size_old(old_view, old);
    let (new_w, new_h) = new_geom.size(new);

    // Cheap scalar checks first to reject changed nodes without touching cold allocations.
    if old.id != *id
        || old.role_tag != *role_tag
        || !old.flags.same_for_epoch(*flags)
        || old.vis_flags != *vis_flags
        || !old.layout_flags.same_for_epoch(*layout_flags)
        || old_w.to_bits() != new_w.to_bits()
        || old_h.to_bits() != new_h.to_bits()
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
        && same_node_cold(&old.cold, cold, false)
}

/// Debug-only check: whether a completed `CommitKind::Rebuild` produced the same present tree
/// (topology, parent-space layout, visuals, text, focus/a11y metadata, and handler presence) as
/// the previous commit, ignoring live-value updates and unchanged unfocused text inputs.
#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn rebuild_unchanged(
    tree: &types::TreeState,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    taffy: &LayoutEngine,
    delta: &types::CommitDelta,
) -> bool {
    if !delta.inserted.is_empty()
        || !delta.removed.is_empty()
        || !delta.topo_changed.is_empty()
        || !delta.parked.is_empty()
        || !delta.unparked.is_empty()
        || !undo.exiting_changed.is_empty()
    {
        return false;
    }
    let old_view = tree.old_tree_view(old_scratch, undo);
    let old_geom = tree.prev_geom(taffy);
    let new_geom = types::NodeGeom::curr(
        taffy,
        &tree.local_overrides,
        &tree.exiting_boxes,
        &[],
        &tree.root_origins,
    );
    for (s, new_n) in tree.walk_nodes() {
        if !tree.is_present(s) {
            continue;
        }
        if !old_view.old_is_present(s) {
            return false;
        }
        let Some(old_n) = old_view.old_node(s) else {
            return false;
        };
        if old_n.id != new_n.id {
            return false;
        }
        // Focused text inputs mutate `TextEdit` in place before the commit, so skip attributing
        // keys/presses while a field holds focus.
        if new_n.input.as_deref().is_some_and(|i| i.edit.focused)
            || old_n.input.as_deref().is_some_and(|i| i.edit.focused)
        {
            return false;
        }
        let old_r = old_geom.local_of_old(&old_view, old_n);
        let new_r = new_geom.local_with_parent(new_n, new_n.parent().and_then(|p| tree.get_node(p)));
        if old_r.x.to_bits() != new_r.x.to_bits()
            || old_r.y.to_bits() != new_r.y.to_bits()
            || old_r.w.to_bits() != new_r.w.to_bits()
            || old_r.h.to_bits() != new_r.h.to_bits()
        {
            return false;
        }
        if new_n.epoch == old_n.epoch {
            continue;
        }
        if old_n.role_tag != new_n.role_tag
            || !old_n.flags.same_for_epoch(new_n.flags)
            || old_n.vis_flags != new_n.vis_flags
            || !old_n.layout_flags.same_for_epoch(new_n.layout_flags)
            || !types::inset_bits_eq(old_geom.inset(old_n), new_geom.inset(new_n))
            || !old_n.same_motion(new_n)
            || !old_n.same_hover_within(new_n)
            || !old_n.same_lang(new_n)
            || old_n.key != new_n.key
        {
            return false;
        }
        let same_text = match (old_n.text(), new_n.text()) {
            (None, None) => true,
            (Some(a), Some(b)) => same_text_spec(a, b),
            _ => false,
        };
        if !same_text
            || !memo_reuse::same_visual(&old_n.vis, &new_n.vis)
            || !same_handlers(&old_n.handlers, &new_n.handlers)
            || !same_node_cold(&old_n.cold, &new_n.cold, true)
        {
            return false;
        }
    }
    true
}

#[inline]
fn is_line_widget_parent(n: &Node) -> bool {
    n.text().is_some_and(|t| !t.cold.line_widgets.is_empty())
}

#[derive(Default)]
struct KeepEpochScratch {
    candidates: Vec<usize>,
    preserved: Vec<(usize, u32)>,
    old_by_id: HashMap<NodeId, usize>,
}

impl ScratchBuf for KeepEpochScratch {
    fn clear(&mut self) {
        self.candidates.clear();
        self.preserved.clear();
        self.old_by_id.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.candidates, 1024);
        shrink_clear(&mut self.preserved, 1024);
        clear_shrink_map(&mut self.old_by_id, 1024);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.candidates, 64);
        shrink_clear(&mut self.preserved, 64);
        clear_shrink_map(&mut self.old_by_id, 64);
    }
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.candidates)
            .saturating_add(vec_cap_bytes(&self.preserved))
            .saturating_add(map_cap_bytes(&self.old_by_id))
    }
}

rune_core::tls::thread_local! {
    static KEEP_EPOCH_SCRATCH: std::cell::RefCell<ScratchSlot<KeepEpochScratch>> =
        const { std::cell::RefCell::new(ScratchSlot::new()) };
}

fn rest_keep_epoch_scratch() { rest_slot(&KEEP_EPOCH_SCRATCH); }
fn trim_keep_epoch_scratch() { trim_slot(&KEEP_EPOCH_SCRATCH); }

#[inline]
fn take_keep_epoch_scratch() -> ScratchGuard<KeepEpochScratch> {
    take_slot(&KEEP_EPOCH_SCRATCH, rest_keep_epoch_scratch, trim_keep_epoch_scratch)
}

#[cold]
#[inline(never)]
fn fill_old_id_map(
    old_view: &types::OldTreeView<'_>,
    undo: &types::CommitUndo,
    map: &mut HashMap<NodeId, usize>,
) {
    map.clear();
    map.reserve(undo.updated_nodes.len() + undo.removed.len());
    for (s, _) in &undo.updated_nodes {
        if let Some(n) = old_view.old_node(*s) {
            map.entry(n.id).or_insert(*s);
        }
    }
    for (s, _, _, _, _) in &undo.removed {
        if let Some(n) = old_view.old_node(*s) {
            map.entry(n.id).or_insert(*s);
        }
    }
}

/// Gives each rebuilt node in `delta.updated ∪ delta.inserted` the previous commit's `epoch` when
/// its corresponding pre-commit present node in `old_scratch`/`undo` would paint and hit-test
/// identically.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn preserve_unchanged_epochs(
    tree: &mut types::TreeState,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    taffy: &LayoutEngine,
    delta: &types::CommitDelta,
    released_layouts: &[(usize, NodeId, apply_scratch::ReleasedLayoutId)],
    text: &TextSystem,
) {
    debug_assert!(
        released_layouts.windows(2).all(|w| w[0].0 < w[1].0),
        "released_layouts must be strictly sorted by old node slot",
    );
    if delta.updated.is_empty() && delta.inserted.is_empty() {
        return;
    }
    let mut ks = take_keep_epoch_scratch();
    let KeepEpochScratch { candidates, preserved, old_by_id } = &mut *ks;
    candidates.reserve(delta.updated.len() + delta.inserted.len());
    candidates.extend_from_slice(&delta.updated);
    candidates.extend_from_slice(&delta.inserted);
    if candidates.len() > 1 {
        candidates.sort_unstable();
    }
    {
        let old_view = tree.old_tree_view(old_scratch, undo);
        let old_geom = tree.prev_geom(taffy);
        let new_geom = types::NodeGeom::curr(
            taffy,
            &tree.local_overrides,
            &tree.exiting_boxes,
            &[],
            &tree.root_origins,
        );
        let undo_entries = undo.removed.len().saturating_add(undo.updated_nodes.len());
        let mut old_by_id_built = false;
        let mut prev_slot: Option<usize> = None;
        for &s in candidates.as_slice() {
            if prev_slot == Some(s) {
                continue;
            }
            prev_slot = Some(s);
            if !tree.is_present(s) {
                continue;
            }
            let new_n = tree.node(s);
            let oi = if old_view.old_node(s).is_some_and(|n| n.id == new_n.id) {
                s
            } else if candidates.len().saturating_mul(undo_entries) > 4096 {
                if !old_by_id_built {
                    fill_old_id_map(&old_view, undo, old_by_id);
                    old_by_id_built = true;
                }
                let Some(&oi) = old_by_id.get(&new_n.id) else {
                    continue;
                };
                oi
            } else {
                let Some(oi) = old_view.old_slot_by_id(new_n.id, None) else {
                    continue;
                };
                oi
            };
            if !old_view.old_is_present(oi) {
                continue;
            }
            let Some(old_n) = old_view.old_node(oi) else {
                continue;
            };
            if new_n.epoch == old_n.epoch || std::ptr::eq(old_n, new_n) {
                continue;
            }
            // `register_node_hits` promotes direct children of a text node with `line_widgets` into
            // hit targets, so a child cannot keep its epoch if its parent toggled `line_widgets`.
            let new_lw = new_n
                .parent()
                .and_then(|p| tree.get_node(p))
                .is_some_and(is_line_widget_parent);
            let old_lw = old_n
                .parent()
                .and_then(|p| old_view.old_node(p))
                .is_some_and(is_line_widget_parent);
            if old_lw != new_lw {
                continue;
            }
            let released = if released_layouts.is_empty() {
                None
            } else {
                released_layouts
                    .binary_search_by_key(&oi, |&(idx, _, _)| idx)
                    .ok()
                    .filter(|&k| released_layouts[k].1 == old_n.id)
                    .map(|k| released_layouts[k].2)
            };
            if same_node(old_n, new_n, &old_view, old_geom, new_geom, released, text) {
                preserved.push((s, old_n.epoch));
            }
        }
    }
    for &(s, epoch) in preserved.as_slice() {
        let n = tree.node_mut(s);
        n.epoch = epoch;
        n.clear_repainted();
    }
}
