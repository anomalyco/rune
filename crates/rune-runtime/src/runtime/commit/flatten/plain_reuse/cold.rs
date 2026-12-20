//! Out-of-line slow paths and path matchers for [`super`] plain same-slot reuse.

#![forbid(unsafe_code)]

use super::super::*;
use super::{color_bits_eq, cursor_matches_key, has_modal_handler};

#[cold]
#[inline(never)]
pub(super) fn plain_handlers_match_slow(
    el: &crate::cold::Cold<crate::el::Handlers>,
    old: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    // Check `modal` before `Cold::ptr_eq` / `same_handlers`: `same_handlers` short-circuits on
    // pointer equality for `Handlers`, `HandlersMid`, and `HandlersRare`, so a cloned `El`
    // template carrying `modal: Some(...)` must stay excluded explicitly.
    if has_modal_handler(el) {
        return false;
    }
    if crate::cold::Cold::ptr_eq(el, old) {
        return true;
    }
    if has_modal_handler(old) {
        return false;
    }
    el.press_scale.map(f32::to_bits) == old.press_scale.map(f32::to_bits)
        && memo_reuse::same::same_handlers(el, old)
}

#[cold]
#[inline(never)]
pub(super) fn plain_vis_box_paint_eq_slow(a: &Visual, b: &Visual) -> bool {
    let (ab, bb) = (a.box_paint(), b.box_paint());
    color_bits_eq(ab.border, bb.border)
        && color_bits_eq(ab.hover, bb.hover)
        && color_bits_eq(ab.press, bb.press)
        && ab.corners.map(f32::to_bits) == bb.corners.map(f32::to_bits)
        && ab.border_width.to_bits() == bb.border_width.to_bits()
}

#[cold]
#[inline(never)]
pub(super) fn plain_motion_matches_slow(
    layout_flags: types::NodeLayoutFlags,
    el_cold: &crate::el::ElColdSlot,
) -> bool {
    !el_cold.has_memo() && layout_flags.plain_motion_matches(el_cold)
}

#[cold]
#[inline(never)]
pub(super) fn layout_style_eq_slow(a: &CompactStyle, b: &CompactStyle) -> bool {
    a == b
}

#[inline]
fn path_tail<'a>(old_path: &'a str, parent_path: &str) -> Option<&'a str> {
    if old_path.is_empty() {
        return None;
    }
    if parent_path.is_empty() {
        Some(old_path)
    } else {
        old_path
            .strip_prefix(parent_path)
            .and_then(|r| r.strip_prefix('/'))
    }
}

#[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
#[inline]
pub(super) fn keyed_path_matches(old_path: &str, parent_path: &str, key: &str) -> bool {
    let Some(tail) = path_tail(old_path, parent_path) else {
        return false;
    };
    !tail.contains('/') && super::super::segment_matches_key(tail, key)
}

#[inline]
#[doc(hidden)]
pub fn unkeyed_path_matches(old_path: &str, parent_path: &str, index: usize) -> bool {
    let Some(digits) = path_tail(old_path, parent_path).and_then(|t| t.strip_prefix('#')) else {
        return false;
    };
    let b = digits.as_bytes();
    if index < 10 {
        return b.len() == 1 && b[0] == b'0' + index as u8;
    }
    if b.is_empty() || b[0] == b'0' {
        return false;
    }
    let mut parsed = 0usize;
    for &c in b {
        if !c.is_ascii_digit() {
            return false;
        }
        let Some(next) = parsed
            .checked_mul(10)
            .and_then(|v| v.checked_add((c - b'0') as usize))
        else {
            return false;
        };
        parsed = next;
    }
    parsed == index
}

#[cold]
#[inline(never)]
pub(super) fn resync_keyed_root_slow(
    key_str: Option<&str>,
    key_bytes: &[u8],
    index: usize,
    old_limit: usize,
    parent_id: NodeId,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(usize, usize)> {
    // Re-sync `oi` via `path_ids` + `old_node_index` with zero heap allocation using `t.path_buf`
    // scratch so shifted/swapped keyed rows still hit `plain_reuse` and re-align `old_cursor` for
    // all trailing siblings.
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, key_str, index);
    let found = t
        .memo_ctx
        .path_ids
        .get(t.path_buf.as_str())
        .and_then(|id| t.memo_ctx.old_node_index.get(id).copied())
        .filter(|&idx| idx < old_limit);
    t.path_buf.truncate(prev_len);
    cursor_matches_key(
        &t.memo_ctx.old_nodes[..old_limit],
        found?,
        key_bytes,
        parent_id,
    )
}

#[cold]
#[inline(never)]
pub(super) fn match_unkeyed_root_slow(
    old_nodes: &[Node],
    cursor_oi: usize,
    parent_path: &str,
    parent_id: NodeId,
    parent_is_virtual: bool,
    index: usize,
) -> Option<(usize, usize)> {
    let old_root = old_nodes.get(cursor_oi)?;
    // `!old_root.cold.get().is_some()` also proves `old_root` was not a relocated portal root
    // (every portal root populates `NodeRare::portal.meta`), so its path is strictly
    // `node_path(old_parent.path, old_root.key, ordinal)`.
    if old_root.is_moved_stub()
        || old_root.cold.get().is_some()
        || old_root.has_inline_transition()
        || old_root.key.is_some()
    {
        return None;
    }
    // Reject reuse if the old parent was a text node (e.g. `line_widgets`), already moved, or a
    // different parent `NodeId` (whose path bijection proves `old_parent.path == parent_path`).
    let pi = old_root.parent()?;
    let old_parent = old_nodes.get(pi)?;
    if old_parent.is_moved_stub() || old_parent.text().is_some() || old_parent.id != parent_id {
        return None;
    }
    debug_assert_eq!(old_parent.path.as_str(), parent_path);
    let fast_first_unkeyed = index == 0 && cursor_oi == pi + 1 && !parent_is_virtual;
    if !fast_first_unkeyed && !unkeyed_path_matches(old_root.path.as_str(), parent_path, index) {
        return None;
    }
    debug_assert!(unkeyed_path_matches(
        old_root.path.as_str(),
        parent_path,
        index
    ));
    Some((cursor_oi, pi))
}

/// Returns `true` when `el` is a post-windowed virtual list/grid container whose `ElCold`
/// carries only virtualization metadata (no `NodeCold`/`NodeRare` fields, memos, portals, live
/// bindings, scroll, growth, or `on_path` hooks), so [`super::begin_plain_container_owned`] can reuse
/// unchanged mounted children in bulk.
#[inline]
#[doc(hidden)]
pub fn is_plain_virtual_container(el: &El) -> bool {
    if el.cold.has_memo() {
        return false;
    }
    let Some(c) = el.cold.get() else {
        return false;
    };
    if !c.focus.is_empty()
        || c.input.is_some()
        || c.a11y != crate::el::A11y::default()
        || c.label.is_some()
        || c.help.is_some()
        || c.trace_name.is_some()
        || c.trace_namespace.is_some()
        || c.time_scale.to_bits() != 1.0f32.to_bits()
        || c.scroll.is_some()
        || c.scroll_axes != crate::el::ScrollAxes::Y
        || c.help_cut
        || c.help_open
        || c.help_side.is_some()
        || c.selection_enabled.is_some()
        || c.trailing_space_on_double_click.is_some()
        || c.freeze_while_selected.is_some()
    {
        return false;
    }
    let Some(r) = c.rare.get() else {
        return false;
    };
    let base = r.virtual_estimate.is_some()
        && r.virtual_items.is_none()
        && r.virtual_rows.is_none()
        && r.virtual_flat == crate::el::VirtualFlat::None
        && r.expanded_memo.is_none()
        && r.memo_identity.is_none()
        && r.retained.is_none()
        && r.retained_layer.is_none()
        && r.looping.is_none()
        && r.loop_times.is_none()
        && r.transition.is_none()
        && r.motion.is_none()
        && r.ride_bottom.is_none()
        && r.live.is_empty()
        && r.above.is_none()
        && r.above_boundary.is_none()
        && r.portal.is_none()
        && r.span_y_of.is_none()
        && r.frame_motion.is_none()
        && r.opacity_motion.is_none()
        && r.lead.is_none()
        && !r.animated_changes
        && !r.unmirrored
        && r.lang.is_none()
        && !r.width_leads
        && !r.instant_entrances
        && !r.mount_whole
        && !r.modal_exempt
        && r.option_as_alt == crate::el::OptionAsAlt::None
        && r.ime_purpose == crate::ImePurpose::Normal
        && r.window_drag_cold == crate::el::WindowDrag::None
        && r.transition_motion.is_none()
        && r.transition_opacity_motion.is_none()
        && !r.enter_in_instant
        && r.matched.is_none()
        && r.matched_motion.is_none()
        && r.wheel_scrolls.is_none()
        && r.stick_bottom_stop.is_none()
        && r.scroll_snap.is_none()
        && r.on_path.is_none()
        && r.sticky.is_none()
        && r.scroll_edges == crate::el::ScrollEdges::default()
        && r.growth.is_none()
        && r.glide.is_none()
        && r.help_icons.is_empty()
        && r.help_cut_target.is_none()
        && r.help_cut_rest == 0
        && r.help_delay.is_none()
        && r.help_anchor.is_none()
        && r.large_content.is_none()
        && r.material.is_none()
        && r.native_view.is_none()
        && r.aspect_fit.to_bits() == 0.0f32.to_bits()
        && r.list_disc.is_none()
        && r.data.is_empty();
    #[cfg(debug_assertions)]
    let base = base && r.scroll_source.is_none();
    base
}
