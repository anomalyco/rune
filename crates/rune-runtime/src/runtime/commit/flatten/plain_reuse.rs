//! Opportunistic same-slot reuse for unchanged keyed and unkeyed positional plain leaves and
//! 1-level wrapper->leaf rows.
//!
//! When flattening a plain element during a committing pass whose `old_nodes[old_cursor]`
//! subtree matches in path, key/index, flags, inherited state, style, visual, text, and child
//! shape, moves the committed `Node` slice via [`Node::take_moved`] into a `same_path`, `moved`
//! [`memo_reuse::ReusedSpan`] so path hashing, Taffy sync, text prep, `apply`, and
//! `preserve_unchanged_epochs` skip untouched cells/rows with bit-exact parity.

#![forbid(unsafe_code)]

use super::*;

#[doc(hidden)] pub mod container;
mod defer_patch;

#[doc(hidden)] pub use container::{PlainContainerFrame, begin_plain_container_owned, begin_plain_container_ref};
pub(crate) use defer_patch::{
    DeferTextPatchGuard, DeferredTextUndo, commit_deferred_text_patches, restore_moved_and_undo,
};
use defer_patch::{ContentCheck, TextMatch, opt_bytes_eq, short_bytes_eq};

#[doc(hidden)] pub const MAX_PLAIN_REUSE_CHILDREN: usize = 4;
const _: () = assert!(MAX_PLAIN_REUSE_CHILDREN <= 4);

/// Returns `true` when `el` has no text and should flatten through [`PlainContainerFrame`]:
/// either it exceeds [`MAX_PLAIN_REUSE_CHILDREN`] or at least one direct child is itself nested
/// or carries a `memo` payload (which [`try_reuse_plain_same_slot`] cannot match inline).
#[inline]
pub(super) fn is_plain_container(el: &El) -> bool {
    el.text.is_none()
        && (el.children.len() > MAX_PLAIN_REUSE_CHILDREN
            || el
                .children
                .iter()
                .any(|c| !c.children.is_empty() || c.cold.has_memo()))
}

#[inline(always)]
fn has_modal_handler(handlers: &crate::cold::Cold<crate::el::Handlers>) -> bool {
    handlers
        .get()
        .is_some_and(|h| h.rare_get().is_some_and(|r| r.modal.is_some()))
}

#[inline]
fn plain_handlers_match(
    el: &crate::cold::Cold<crate::el::Handlers>,
    old: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    if el.is_empty() && old.is_empty() {
        return true;
    }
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

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static PLAIN_SLOT_REUSE_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PLAIN_SLOT_COALESCED_MERGES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PLAIN_SLOT_DEFER_PATCH_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn plain_slot_reuse_hits() -> u64 {
    PLAIN_SLOT_REUSE_HITS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn plain_slot_coalesced_merges() -> u64 {
    PLAIN_SLOT_COALESCED_MERGES.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn plain_slot_defer_patch_hits() -> u64 {
    PLAIN_SLOT_DEFER_PATCH_HITS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_plain_slot_reuse_hits() {
    PLAIN_SLOT_REUSE_HITS.with(|c| c.set(0));
    PLAIN_SLOT_COALESCED_MERGES.with(|c| c.set(0));
    PLAIN_SLOT_DEFER_PATCH_HITS.with(|c| c.set(0));
}

#[inline(always)]
fn record_defer_patch_hit() {
    #[cfg(any(test, feature = "test-helpers"))]
    PLAIN_SLOT_DEFER_PATCH_HITS.with(|c| c.set(c.get().wrapping_add(1)));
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
fn keyed_path_matches(old_path: &str, parent_path: &str, key: &str) -> bool {
    let Some(tail) = path_tail(old_path, parent_path) else {
        return false;
    };
    !tail.contains('/') && super::segment_matches_key(tail, key)
}

#[inline]
#[doc(hidden)] pub fn unkeyed_path_matches(old_path: &str, parent_path: &str, index: usize) -> bool {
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

#[inline(always)]
fn color_bits_eq(a: Color, b: Color) -> bool {
    a.r.to_bits() == b.r.to_bits()
        && a.g.to_bits() == b.g.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.a.to_bits() == b.a.to_bits()
}

#[inline(always)]
fn plain_vis_eq(a: &Visual, b: &Visual) -> bool {
    color_bits_eq(a.fill, b.fill)
        && a.radius.to_bits() == b.radius.to_bits()
        && a.opacity.to_bits() == b.opacity.to_bits()
        && a.cold.is_empty()
        && b.cold.is_empty()
        && (crate::el::VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold) || {
            let (ab, bb) = (a.box_paint(), b.box_paint());
            color_bits_eq(ab.border, bb.border)
                && color_bits_eq(ab.hover, bb.hover)
                && color_bits_eq(ab.press, bb.press)
                && ab.corners.map(f32::to_bits) == bb.corners.map(f32::to_bits)
                && ab.border_width.to_bits() == bb.border_width.to_bits()
        })
}

/// Returns `true` when `el` is a post-windowed virtual list/grid container whose `ElCold`
/// carries only virtualization metadata (no `NodeCold`/`NodeRare` fields, memos, portals, live
/// bindings, scroll, growth, or `on_path` hooks), so [`begin_plain_container_owned`] can reuse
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

#[allow(clippy::too_many_arguments)]
#[inline]
fn plain_node_matches(
    el: &El,
    old: &Node,
    is_root: bool,
    is_virtual: bool,
    content: ContentCheck,
    expected_flags: types::NodeFlags,
    motion: Spring,
    parent_hover_within_idx: u8,
    parent_lang_idx: u8,
    scale_bits: u32,
    foreground: Option<Color>,
    taffy: &LayoutEngine,
    tables: &types::NodeTables,
) -> bool {
    if is_root {
        debug_assert!(!old.is_moved_stub() && old.cold.get().is_none() && !el.cold.has_memo());
    } else if old.is_moved_stub() || old.cold.get().is_some() || el.cold.has_memo() {
        return false;
    }
    if old.has_table_overflow()
        || (is_virtual && old.has_inline_cold())
        || (!is_virtual && !old.layout_flags.plain_motion_matches(&el.cold))
        || !plain_handlers_match(&el.handlers, &old.handlers)
        || el.role == crate::el::RoleTag::CUSTOM
        || el.role != old.role_tag
        || el.vis_flags != crate::el::VisualFlags::default()
        || old.vis_flags != crate::el::VisualFlags::default()
        || el.scale.to_bits() != 1.0f32.to_bits()
        || el.style.is_hidden()
        || matches!(el.style.position(), Position::Absolute | Position::Fixed)
    {
        return false;
    }
    let mut el_flags = el.flags;
    if is_root {
        el_flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, false);
        if is_virtual {
            el_flags.set(crate::el::ElFlags::HAS_VIRTUAL, false);
        }
    }
    if el_flags != crate::el::ElFlags::default() {
        return false;
    }
    let mut old_flags = old.flags;
    old_flags.clear_commit_marks();
    old_flags.set(types::NodeFlags::SCALE_TRACK, false);
    old_flags.set(types::NodeFlags::GROUP_FADE, false);
    old_flags.set(types::NodeFlags::VIRTUAL_MOUNT, false);
    old_flags.set(types::NodeFlags::DEFERRED_OFFSCREEN, false);
    if old_flags != expected_flags
        || old.hover_within_idx != parent_hover_within_idx
        || old.lang_idx != parent_lang_idx
        || tables.node_motion(old) != motion
        || !plain_vis_eq(&el.vis, &old.vis)
    {
        return false;
    }
    match (el.text.as_deref(), old.text()) {
        (None, None) => {}
        (Some(new_t), Some(old_t)) => match defer_patch::match_plain_text(
            new_t,
            old_t,
            old.deferred_offscreen(),
            content,
            scale_bits,
            foreground,
        ) {
            TextMatch::Equal => {}
            TextMatch::DeferPatch if content == ContentCheck::KnownDifferDefer => {}
            TextMatch::DeferPatch | TextMatch::Mismatch => return false,
        },
        _ => return false,
    }
    taffy.can_reuse(old.id.0, old.taffy) && {
        let old_style = taffy.style(old.taffy);
        el.style.bits_eq(old_style) || el.style == *old_style
    }
}

struct MatchedPlainRoot {
    parent_idx: usize,
    oi: usize,
    old_root_parent: Option<usize>,
    root_flags: types::NodeFlags,
    new_vm: bool,
    is_virtual: bool,
    root_in_whole_rows: bool,
    can_coalesce_parent: bool,
    hw_idx: u8,
    lang_idx: u8,
}

/// Whether `parent_node` meets the plain-reuse parent preconditions required before matching or
/// coalescing plain keyed children under it.
#[inline]
#[doc(hidden)] pub fn is_plain_reuse_parent(parent_node: &Node) -> bool {
    parent_node.id != NodeId(0)
        && !parent_node.hidden()
        && !parent_node.in_secure()
        && !parent_node.is_secure()
        && !parent_node.directed()
        && parent_node.flow() == crate::el::Flow::Ltr
        && parent_node.trace_namespace.is_none()
        && parent_node.text().is_none()
        && parent_node.hover_within_idx != types::NodeTables::OVERFLOW
        && parent_node.lang_idx != types::NodeTables::OVERFLOW
}

/// Whether `parent_node` permits coalescing contiguous keyed plain siblings into one
/// multi-sibling [`memo_reuse::ReusedSpan`] (non-growth, non-virtual-mount parents, plus 2D
/// grids and horizontal virtual lists where `VirtualList::uses_growth_rows()` is false).
#[inline]
#[doc(hidden)] pub fn can_coalesce_keyed_parent(parent_node: &Node, taffy: &LayoutEngine) -> bool {
    !parent_node.virtual_mount()
        && parent_node.growth.is_none()
        && (!parent_node.virtual_list() || {
            let pst = taffy.style(parent_node.taffy);
            pst.display() == Display::Grid
                || matches!(
                    pst.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                )
        })
}

/// Validates that `el` at `at` matches `t.memo_ctx.old_nodes[old_cursor]` using a pointer-free
/// `NodeId` + inline `ElKey` path proof, re-syncing via `path_ids` + `old_node_index` on keyed
/// cursor mismatches (e.g. head insertions, removals, or swaps) so trailing unchanged siblings
/// still plain-reuse with zero allocations.
#[inline]
fn match_plain_root(
    el: &El,
    at: Place,
    is_virtual: bool,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<MatchedPlainRoot> {
    let parent_idx = at.parent?;
    if at.parent_sx.is_some()
        || !t.memo_ctx.committing
        || (!is_virtual && el.cold.plain_instant_motion().is_none())
        || el.cold.has_memo()
        || t.memo_ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    if old_limit == 0 {
        return None;
    }
    let parent_node = &t.nodes[parent_idx];
    if !is_plain_reuse_parent(parent_node) {
        return None;
    }
    let key = el.key.as_bytes();
    let cursor_oi = t.memo_ctx.old_cursor;
    let parent_id = parent_node.id;
    let cursor_matches_key = |oi: usize, k: &[u8]| -> Option<(usize, usize)> {
        let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
        let r = old_nodes.get(oi)?;
        if r.is_moved_stub() || r.cold.get().is_some() || r.has_inline_transition()
            || !r.key.as_deref().is_some_and(|rk| short_bytes_eq(rk.as_bytes(), k))
        {
            return None;
        }
        let pi = r.parent()?;
        let p = old_nodes.get(pi)?;
        (!p.is_moved_stub() && p.text().is_none() && p.id == parent_id).then_some((oi, pi))
    };
    let (oi, old_parent_idx) = match key {
        Some(k) => {
            let matched = if let Some(pair) = cursor_matches_key(cursor_oi, k) {
                pair
            } else {
                // Re-sync `oi` via `path_ids` + `old_node_index` with zero heap allocation using
                // `t.path_buf` scratch so shifted/swapped keyed rows still hit `plain_reuse` and
                // re-align `old_cursor` for all trailing siblings.
                let prev_len = t.path_buf.len();
                push_segment(t.path_buf, el.key.as_deref(), at.index);
                let found = t
                    .memo_ctx
                    .path_ids
                    .get(t.path_buf.as_str())
                    .and_then(|id| t.memo_ctx.old_node_index.get(id).copied())
                    .filter(|&idx| idx < old_limit);
                t.path_buf.truncate(prev_len);
                cursor_matches_key(found?, k)?
            };
            #[cfg(debug_assertions)]
            {
                let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
                debug_assert_eq!(old_nodes[matched.1].path.as_str(), t.path_buf.as_str());
                debug_assert!(el.key.as_deref().is_some_and(|ks| keyed_path_matches(old_nodes[matched.0].path.as_str(), t.path_buf, ks)));
            }
            matched
        }
        None => {
            let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
            let old_root = old_nodes.get(cursor_oi)?;
            // `!old_root.cold.get().is_some()` also proves `old_root` was not a relocated portal
            // root (every portal root populates `NodeRare::portal.meta`), so its path is strictly
            // `node_path(old_parent.path, old_root.key, ordinal)`.
            if old_root.is_moved_stub() || old_root.cold.get().is_some() || old_root.has_inline_transition() || old_root.key.is_some() {
                return None;
            }
            // Reject reuse if the old parent was a text node (e.g. `line_widgets`), already moved,
            // or a different parent `NodeId` (whose path bijection proves `old_parent.path == t.path_buf`).
            let pi = old_root.parent()?;
            let old_parent = old_nodes.get(pi)?;
            if old_parent.is_moved_stub() || old_parent.text().is_some() || old_parent.id != parent_id {
                return None;
            }
            debug_assert_eq!(old_parent.path.as_str(), t.path_buf.as_str());
            let fast_first_unkeyed = at.index == 0 && cursor_oi == pi + 1 && !parent_node.virtual_list() && !parent_node.virtual_items();
            if !fast_first_unkeyed && !unkeyed_path_matches(old_root.path.as_str(), t.path_buf, at.index) {
                return None;
            }
            debug_assert!(unkeyed_path_matches(old_root.path.as_str(), t.path_buf, at.index));
            (cursor_oi, pi)
        }
    };
    let old_root = &t.memo_ctx.old_nodes[oi];
    let mut root_flags = types::NodeFlags::default();
    root_flags.set_in_row(at.in_row);
    root_flags.set(
        types::NodeFlags::INSTANT_CHANGES,
        parent_node.instant_changes(),
    );
    root_flags.set(
        types::NodeFlags::INSTANT_ENTRANCES,
        parent_node.instant_entrances(),
    );
    root_flags.set(types::NodeFlags::INERT, parent_node.inert());
    root_flags.set(types::NodeFlags::SELECTION_OFF, parent_node.selection_off());
    root_flags.set(types::NodeFlags::IN_FLOW, true);
    root_flags.set(
        types::NodeFlags::FREEZE_WHILE_SELECTED,
        parent_node.freeze_while_selected(),
    );
    let root_in_whole_rows = parent_node.in_whole_rows() || el.style.whole_rows_column();
    root_flags.set(types::NodeFlags::IN_WHOLE_ROWS, root_in_whole_rows);
    root_flags.set(types::NodeFlags::VIRTUAL_LIST, is_virtual);
    let hw_idx = parent_node.hover_within_idx;
    let lang_idx = parent_node.lang_idx;
    if !plain_node_matches(
        el,
        old_root,
        true,
        is_virtual,
        ContentCheck::Unchecked,
        root_flags,
        at.motion,
        hw_idx,
        lang_idx,
        t.scale.to_bits(),
        t.memo_ctx.foreground,
        t.taffy,
        t.memo_ctx.tables,
    ) {
        return None;
    }
    let new_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    // Coalesce contiguous *keyed* plain siblings under non-growth, non-virtual-mount parents (and
    // 2D grids / horizontal virtual lists where `VirtualList::uses_growth_rows()` is false) so
    // downstream `TreeScanSummary::carry_range`, `place_with_reused`, and `apply` run in O(spans)
    // instead of O(cells). Keep unkeyed siblings uncoalesced so every unkeyed `ReusedSpan` root
    // stays individually visible at `span.new_start` to `apply/unkeyed.rs`.
    let can_coalesce_parent = key.is_some()
        && at.in_row == RowLayout::Free
        && can_coalesce_keyed_parent(parent_node, t.taffy);
    Some(MatchedPlainRoot {
        parent_idx,
        oi,
        old_root_parent: Some(old_parent_idx),
        root_flags,
        new_vm,
        is_virtual,
        root_in_whole_rows,
        can_coalesce_parent,
        hw_idx,
        lang_idx,
    })
}

#[inline(always)]
fn take_reused_node(slot: &mut Node, parent_idx: usize, virtual_mount: bool) -> Node {
    let mut n = Node::take_moved_inner(slot, false);
    n.flags.set(types::NodeFlags::REBUILT, true);
    n.flags.set(types::NodeFlags::REPAINTED, false);
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(virtual_mount);
    n.set_parent(Some(parent_idx));
    n.geom_flags = types::NodeGeomFlags::ZERO;
    n
}

#[inline]
fn record_reused_span(
    t: &mut FlattenTarget<'_, '_>,
    m: &MatchedPlainRoot,
    new_start: usize,
    span_len: usize,
) {
    if m.can_coalesce_parent
        && let Some(last) = t.memo_ctx.reused.last_mut()
        && last.same_path
        && last.moved
        && last.new_start + last.len == new_start
        && last.old_start + last.len == m.oi
        && t.nodes[last.new_start].parent() == Some(m.parent_idx)
        && t.memo_ctx.old_nodes[last.old_start].parent() == m.old_root_parent
        && t.nodes[last.new_start].virtual_mount() == m.new_vm
        && t.nodes[last.new_start].key.as_deref().is_some()
        && t.nodes[last.new_start].cold.get().is_none() && !t.nodes[last.new_start].has_inline_transition()
        && !has_modal_handler(&t.nodes[last.new_start].handlers)
        && t.nodes[last.new_start].flow() == crate::el::Flow::Ltr
        && !t.nodes[last.new_start].virtual_list()
    {
        last.len += span_len;
        #[cfg(any(test, feature = "test-helpers"))]
        PLAIN_SLOT_COALESCED_MERGES.with(|c| c.set(c.get().wrapping_add(1)));
    } else {
        t.memo_ctx.reused.push(memo_reuse::ReusedSpan {
            new_start,
            old_start: m.oi,
            len: span_len,
            same_path: true,
            moved: true,
        });
    }
    #[cfg(any(test, feature = "test-helpers"))]
    PLAIN_SLOT_REUSE_HITS.with(|c| c.set(c.get().wrapping_add(1)));
}

#[inline]
fn match_plain_same_slot(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(MatchedPlainRoot, u8)> {
    let child_len = el.children.len();
    if child_len > MAX_PLAIN_REUSE_CHILDREN || (child_len > 0 && el.text.is_some()) {
        return None;
    }
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    let span_len = 1 + child_len;
    let matched = match_plain_root(el, at, false, t)?;
    let oi = matched.oi;
    let end = oi.checked_add(span_len)?;
    if end > old_limit {
        return None;
    }
    let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
    if end < old_limit && old_nodes[end].parent().is_some_and(|p| p >= oi) {
        return None;
    }
    let mut patch_mask: u8 = 0;
    if child_len > 0 {
        let parent_node = &t.nodes[matched.parent_idx];
        // Fast pre-check over child identity and text content so 1-dirty-leaf rows (e.g. steady
        // child 0 + mutated child 1) bail before comparing styles on unchanged earlier children.
        for (k, child) in el.children.iter().enumerate() {
            let old_child = &old_nodes[oi + 1 + k];
            if !child.children.is_empty()
                || old_child.parent() != Some(oi)
                || old_child.cold.get().is_some()
                || !old_child.layout_flags.plain_motion_matches(&child.cold)
                || !opt_bytes_eq(old_child.key.as_deref().map(str::as_bytes), child.key.as_bytes())
            {
                return None;
            }
            if let (Some(nt), Some(ot)) = (child.text.as_deref(), old_child.text()) {
                if nt.is_input_plain_content() || ot.is_input_plain_content() {
                    return None;
                }
                if !nt.content_eq(ot) {
                    if !defer_patch::can_patch_child(
                        child, old_child, old_nodes[oi].taffy, matched.lang_idx, t.taffy,
                        patch_mask != 0,
                    ) {
                        return None;
                    }
                    patch_mask |= 1u8 << k;
                }
            }
        }
        let child_in_row = match at.in_row {
            RowLayout::Free if parent_node.growth.is_some() => RowLayout::Snaps,
            r => r,
        };
        let mut child_flags = matched.root_flags;
        child_flags.set_in_row(child_in_row);
        let (scale_bits, fg) = (t.scale.to_bits(), t.memo_ctx.foreground);
        for (k, child) in el.children.iter().enumerate() {
            child_flags.set(
                types::NodeFlags::IN_WHOLE_ROWS,
                matched.root_in_whole_rows || child.style.whole_rows_column(),
            );
            let old_child = &old_nodes[oi + 1 + k];
            let content = if (patch_mask & (1u8 << k)) != 0 { ContentCheck::KnownDifferDefer } else { ContentCheck::KnownEqual };
            if !plain_node_matches(
                child,
                old_child,
                false,
                false,
                content,
                child_flags,
                at.motion,
                matched.hw_idx,
                matched.lang_idx,
                scale_bits,
                fg,
                t.taffy,
                t.memo_ctx.tables,
            ) {
                return None;
            }
            debug_assert_eq!(
                old_child.path.as_str(),
                node_path(old_nodes[oi].path.as_str(), child.key.as_deref(), k).as_str()
            );
        }
    }
    Some((matched, patch_mask))
}

#[inline]
fn move_plain_same_slot(
    matched: MatchedPlainRoot,
    span_len: usize,
    t: &mut FlattenTarget<'_, '_>,
) -> (usize, SlotId) {
    let oi = matched.oi;
    let new_start = t.nodes.len();
    let root_taffy = t.memo_ctx.old_nodes[oi].taffy;
    let mut batch = [SlotId(0); MAX_PLAIN_REUSE_CHILDREN + 1];
    for (k, dst) in batch.iter_mut().take(span_len).enumerate() {
        *dst = t.memo_ctx.old_nodes[oi + k].taffy;
    }
    t.taffy
        .reuse_contiguous_slots(&batch[..span_len], new_start as u32);
    for k in 0..span_len {
        let slot = &mut t.memo_ctx.old_nodes[oi + k];
        let n = take_reused_node(
            slot,
            if k == 0 {
                matched.parent_idx
            } else {
                new_start
            },
            k == 0 && matched.new_vm,
        );
        // Preserve `n.geom_flags` from the moved `old` node (`plain_node_matches` guarantees
        // identical style and `!old.has_table_overflow()`).
        t.nodes.push(n);
    }
    t.memo_ctx.old_cursor = oi + span_len;
    record_reused_span(t, &matched, new_start, span_len);
    (new_start, root_taffy)
}

/// Opportunistically reuses an unchanged keyed or unkeyed positional plain leaf or 1-level
/// wrapper->leaf subtree from `t.memo_ctx.old_nodes[old_cursor]` as a `same_path`, `moved`
/// [`memo_reuse::ReusedSpan`], skipping path hashing, Taffy reconciliation, text preparation, and
/// `apply`/`PaintKeep` diffing while failing closed on any non-plain element, mismatched or
/// `modal` handler, cold metadata, or inherited change.
///
/// Inside an active `DeferTextPatchGuard` pass, a 1-level row whose only change is plain leaf
/// text content on `DEFERRED_OFFSCREEN` children is also reused by patching the moved
/// [`types::NodeText`] in place.
#[inline]
#[doc(hidden)] pub fn try_reuse_plain_same_slot(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let (matched, patch_mask) = match_plain_same_slot(el, at, t)?;
    let old_start = matched.oi;
    let (new_start, root_taffy) = move_plain_same_slot(matched, 1 + el.children.len(), t);
    if patch_mask != 0 {
        defer_patch::apply_patch_mask(
            t.nodes, t.memo_ctx.old_nodes, t.taffy, old_start, new_start, patch_mask,
            t.scale.to_bits(), t.memo_ctx.foreground, |k| el.children[k].text.clone(),
        );
    }
    Some((root_taffy, false))
}

/// Owned counterpart of [`try_reuse_plain_same_slot`] that moves [`crate::cold::SharedBox<TextSpec>`]
/// payloads out of `el.children` when patching dirty `DEFERRED_OFFSCREEN` leaves, avoiding a
/// `TextSpec` / string clone when uniquely owned. Leaves `el` untouched when returning `None`.
#[inline]
pub(super) fn try_reuse_plain_same_slot_owned(
    el: &mut El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let (matched, patch_mask) = match_plain_same_slot(el, at, t)?;
    let old_start = matched.oi;
    let (new_start, root_taffy) = move_plain_same_slot(matched, 1 + el.children.len(), t);
    if patch_mask != 0 {
        defer_patch::apply_patch_mask(
            t.nodes, t.memo_ctx.old_nodes, t.taffy, old_start, new_start, patch_mask,
            t.scale.to_bits(), t.memo_ctx.foreground, |k| el.children[k].text.take(),
        );
    }
    Some((root_taffy, false))
}

#[cfg(test)]
mod tests {
    use rune_layout::{Dimension, LayoutStyle};

    use super::{ContentCheck, TextMatch, defer_patch, opt_bytes_eq, short_bytes_eq};
    use crate::el::{TextSpec, TextStr};

    #[test]
    fn short_bytes_eq_and_opt_bytes_eq_parity() {
        for len in 0..=32usize {
            let a: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
                .collect();
            assert!(short_bytes_eq(&a, &a.clone()));
            let mut b = a.clone();
            for pos in 0..len {
                b[pos] ^= 0x01;
                assert!(!short_bytes_eq(&a, &b), "len={len} pos={pos}");
                b[pos] = a[pos];
            }
            for other_len in 0..=32usize {
                let c: Vec<u8> = (0..other_len)
                    .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
                    .collect();
                assert_eq!(short_bytes_eq(&a, &c), len == other_len);
            }
        }
        assert!(opt_bytes_eq(None, None));
        assert!(!opt_bytes_eq(None, Some(b"")));
        assert!(!opt_bytes_eq(Some(b""), None));
        assert!(opt_bytes_eq(Some(b"g-1234"), Some(b"g-1234")));
        assert!(!opt_bytes_eq(Some(b"g-1234"), Some(b"g-1235")));
        assert!(!opt_bytes_eq(Some(b"row-12345"), Some(b"row-1234")));
    }

    #[test]
    fn match_plain_text_content_check_parity() {
        let scale_bits = 1.0f32.to_bits();
        let mut old_keyed = TextSpec::new(TextStr::from_static("alpha"));
        old_keyed.set_shape(Some((scale_bits, 1)));
        let mut old_deferred = TextSpec::new(TextStr::from_static("alpha"));
        old_deferred.defer_shape_at_scale(scale_bits);

        let same = TextSpec::new(TextStr::from("alpha"));
        let diff = TextSpec::new(TextStr::from("beta"));

        for (old, is_def) in [(&old_keyed, false), (&old_deferred, true)] {
            assert_eq!(
                defer_patch::match_plain_text(&same, old, is_def, ContentCheck::Unchecked, scale_bits, None),
                TextMatch::Equal
            );
            assert_eq!(
                defer_patch::match_plain_text(&same, old, is_def, ContentCheck::KnownEqual, scale_bits, None),
                TextMatch::Equal
            );
            assert_eq!(
                defer_patch::match_plain_text(&diff, old, is_def, ContentCheck::Unchecked, scale_bits, None),
                TextMatch::Mismatch
            );
        }
        assert_eq!(
            defer_patch::match_plain_text(&diff, &old_deferred, true, ContentCheck::KnownDifferDefer, scale_bits, None),
            TextMatch::DeferPatch
        );
        assert_eq!(
            defer_patch::match_plain_text(&diff, &old_keyed, false, ContentCheck::KnownDifferDefer, scale_bits, None),
            TextMatch::Mismatch
        );

        let mut trunc = TextSpec::new(TextStr::from("beta"));
        trunc.truncate = true;
        assert_eq!(
            defer_patch::match_plain_text(&trunc, &old_deferred, true, ContentCheck::KnownDifferDefer, scale_bits, None),
            TextMatch::Mismatch
        );

        let mut wrapped_same = TextSpec::new(TextStr::from("alpha"));
        wrapped_same.wrap = true;
        assert_eq!(
            defer_patch::match_plain_text(&wrapped_same, &old_keyed, false, ContentCheck::KnownEqual, scale_bits, None),
            TextMatch::Mismatch
        );
    }

    #[test]
    fn match_plain_text_rejects_input_plain_content() {
        let scale_bits = 1.0f32.to_bits();
        let make = |s: &'static str, input_plain: bool, shape: Option<bool>| {
            let mut spec = TextSpec::new(TextStr::from_static(s));
            match shape {
                Some(true) => spec.defer_shape_at_scale(scale_bits),
                Some(false) => spec.set_shape(Some((scale_bits, 1))),
                None => {}
            }
            spec.set_input_plain_content(input_plain);
            spec
        };
        let checks = [
            ContentCheck::Unchecked,
            ContentCheck::KnownEqual,
            ContentCheck::KnownDifferDefer,
        ];
        for (new_in, old_in) in [(true, false), (false, true), (true, true)] {
            for old_def in [false, true] {
                let new_t = make("", new_in, None);
                let old_t = make("alpha", old_in, Some(old_def));
                for check in checks {
                    assert_eq!(
                        defer_patch::match_plain_text(&new_t, &old_t, old_def, check, scale_bits, None),
                        TextMatch::Mismatch,
                        "new_in={new_in} old_in={old_in} old_def={old_def} check={check:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn layout_style_bits_eq_fallback_parity() {
        let base = LayoutStyle::default();
        assert!(base.bits_eq(&base));

        let mut pos_zero = base.clone();
        pos_zero.set_width(Dimension::length(0.0));
        let mut neg_zero = base.clone();
        neg_zero.set_width(Dimension::length(-0.0));
        assert!(!pos_zero.bits_eq(&neg_zero));
        assert_eq!(pos_zero.bits_eq(&neg_zero) || pos_zero == neg_zero, pos_zero == neg_zero);

        let mut nan_a = base.clone();
        nan_a.set_width(Dimension::length(f32::NAN));
        let mut nan_b = base.clone();
        nan_b.set_width(Dimension::length(f32::NAN));
        assert_eq!(nan_a.bits_eq(&nan_b) || nan_a == nan_b, nan_a == nan_b);

        let mut cold_a = base.clone();
        cold_a.set_margin_left(4.0);
        let cold_b = cold_a.clone();
        assert!(!cold_a.bits_eq(&cold_b));
        assert!(cold_a.bits_eq(&cold_b) || cold_a == cold_b);
    }
}
