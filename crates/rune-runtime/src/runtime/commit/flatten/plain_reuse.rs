//! Opportunistic same-slot reuse for unchanged keyed and unkeyed positional plain leaves and
//! 1-level wrapper->leaf rows.
//!
//! When flattening a plain element during a committing pass whose live present `TreeState`
//! subtree matches in path, key/index, flags, inherited state, style, visual, text, and child
//! shape, keeps the committed `Node` slots untouched in place and marks them reused in
//! `LayoutEngine` so path hashing, Taffy sync, text prep, `apply`, and
//! `preserve_unchanged_epochs` skip untouched cells/rows with bit-exact parity.

#![forbid(unsafe_code)]

use super::*;

#[doc(hidden)] pub mod container;
mod defer_patch;
mod slot;

#[doc(hidden)] pub use container::{PlainContainerFrame, begin_plain_container_owned, begin_plain_container_ref};
pub(crate) use defer_patch::{
    DeferTextPatchGuard, DeferredTextUndo, commit_deferred_text_patches, restore_deferred_text_undo,
};
use defer_patch::{ContentCheck, TextMatch, short_bytes_eq};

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
fn record_plain_reuse_hit() {
    #[cfg(any(test, feature = "test-helpers"))]
    PLAIN_SLOT_REUSE_HITS.with(|c| c.set(c.get().wrapping_add(1)));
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
    ((a.r.to_bits() ^ b.r.to_bits())
        | (a.g.to_bits() ^ b.g.to_bits())
        | (a.b.to_bits() ^ b.b.to_bits())
        | (a.a.to_bits() ^ b.a.to_bits()))
        == 0
}

#[inline(always)]
fn plain_vis_eq(a: &Visual, b: &Visual) -> bool {
    color_bits_eq(a.fill, b.fill)
        && a.radius.to_bits() == b.radius.to_bits()
        && a.opacity.to_bits() == b.opacity.to_bits()
        && ((a.cold.extra_get().is_none() && b.cold.extra_get().is_none()) || plain_vis_extra_eq(a, b))
}

#[inline(never)]
fn plain_vis_extra_eq(a: &Visual, b: &Visual) -> bool {
    if a.cold.extra_get().is_some_and(|e| !e.cold.is_empty())
        || b.cold.extra_get().is_some_and(|e| !e.cold.is_empty())
    {
        return false;
    }
    crate::el::VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold) || {
        let (ab, bb) = (a.box_paint(), b.box_paint());
        color_bits_eq(ab.border, bb.border)
            && color_bits_eq(ab.hover, bb.hover)
            && color_bits_eq(ab.press, bb.press)
            && ab.corners.map(f32::to_bits) == bb.corners.map(f32::to_bits)
            && ab.border_width.to_bits() == bb.border_width.to_bits()
    }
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
        && r.text_wrap.is_none()
        && r.font_synthesis.is_none()
        && r.calibrate_baseline.is_none()
        && !r.width_leads
        && !r.instant_entrances
        && !r.mount_whole
        && !r.modal_exempt
        && !r.contents
        && r.option_as_alt == crate::el::OptionAsAlt::None
        && r.ime_purpose == crate::ImePurpose::Normal && !r.private_input
        && r.window_drag_cold == crate::el::WindowDrag::None
        && r.transition_motion.is_none()
        && r.transition_opacity_motion.is_none()
        && !r.enter_in_instant
        && !r.opacity_in_unprompted
        && r.matched.is_none()
        && r.matched_motion.is_none()
        && r.wheel_scrolls.is_none()
        && r.stick_bottom_stop.is_none()
        && r.maintain_visible.is_none()
        && r.scroll_snap.is_none()
        && r.scroll_physics.is_none()
        && r.key_scroll.is_none()
        && r.focus_reveal.is_none()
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

const PLAIN_REUSE_IGNORE_FLAGS: u32 = types::NodeFlags::REBUILT
    | types::NodeFlags::REPAINTED
    | types::NodeFlags::SCALE_TRACK
    | types::NodeFlags::GROUP_FADE
    | types::NodeFlags::VIRTUAL_MOUNT
    | types::NodeFlags::DEFERRED_OFFSCREEN
    | types::NodeFlags::IMPLICIT_STATIC;

#[inline(always)]
pub(super) fn split_plain_extra(old: &Node) -> Option<Option<&types::NodeText>> {
    match old.cold.extra() {
        None => Some(None),
        Some(ex) if ex.cold.is_empty() => Some(ex.text.as_ref()),
        Some(_) => None,
    }
}

use defer_patch::PendingUndoGuard;
use slot::{PlainChildCtx, ReuseRun, slot_needs_touch};

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn plain_node_matches<const IS_ROOT: bool, const IS_VIRTUAL: bool, const CHECK_MOTION: bool>(
    el: &El,
    old: &Node,
    old_text: Option<&TextSpec>,
    expected_inline_cold: u8,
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
    debug_assert!(old.cold.get().is_none() && !el.cold.has_memo());
    if CHECK_MOTION && old.layout_flags.inline_cold_bits() != expected_inline_cold {
        return false;
    }
    debug_assert!(CHECK_MOTION || old.layout_flags.inline_cold_bits() == expected_inline_cold);
    if old.has_table_overflow()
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
    if IS_ROOT {
        el_flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, false);
        if IS_VIRTUAL {
            el_flags.set(crate::el::ElFlags::HAS_VIRTUAL, false);
        }
    }
    if el_flags != crate::el::ElFlags::default()
        || (old.flags.0 & !PLAIN_REUSE_IGNORE_FLAGS) != expected_flags.0
        || old.hover_within_idx != parent_hover_within_idx
        || old.lang_idx != parent_lang_idx
        || tables.node_motion(old) != motion
        || !plain_vis_eq(&el.vis, &old.vis)
    {
        return false;
    }
    match (el.text.as_deref(), old_text) {
        (None, None) => {}
        (Some(new_t), Some(old_t)) => {
            let no_hb = old.layout_flags.text_no_hard_break();
            let tm = if content == ContentCheck::Unchecked {
                defer_patch::match_plain_text(new_t, old_t, old.deferred_offscreen(), no_hb, content, scale_bits, foreground)
            } else {
                defer_patch::match_plain_text_checked(new_t, old_t, old.deferred_offscreen(), no_hb, content, scale_bits, foreground)
            };
            match tm {
                TextMatch::Equal => {}
                TextMatch::DeferPatch if content == ContentCheck::KnownDifferDefer => {}
                TextMatch::DeferPatch | TextMatch::Mismatch => return false,
            }
        }
        _ => return false,
    }
    debug_assert!(taffy.can_reuse(old.id.0, old.taffy));
    debug_assert!(!taffy.is_used_this_commit(old.id.0));
    let old_style = taffy.style(old.taffy);
    el.style.bits_eq(old_style) || el.style == *old_style
}

pub(super) struct MatchedPlainRoot {
    pub(super) parent_idx: usize,
    pub(super) slot: types::NodeSlot,
    pub(super) new_vm: bool,
    pub(super) is_virtual: bool,
    pub(super) needs_touch: bool,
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
        && parent_node.text_wrap.is_none()
        && parent_node.text().is_none()
        && parent_node.hover_within_idx != types::NodeTables::OVERFLOW
        && parent_node.lang_idx != types::NodeTables::OVERFLOW
        && parent_node.font_synthesis().is_all()
        && !parent_node.calibrate_baseline()
}

/// Whether `parent_node` permits coalescing contiguous keyed plain siblings (non-growth,
/// non-virtual-mount parents, plus 2D grids and horizontal virtual lists where
/// `VirtualList::uses_growth_rows()` is false).
#[inline]
#[doc(hidden)] pub fn can_coalesce_keyed_parent(parent_node: &Node, taffy: &LayoutEngine) -> bool {
    !parent_node.virtual_mount()
        && parent_node.growth.is_none()
        && (!parent_node.virtual_list() || {
            let pst = taffy.style(parent_node.taffy);
            pst.display() == Display::Grid
                || matches!(pst.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
        })
}

#[inline(always)]
fn keyed_slot_matches(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    parent_idx: usize,
    scope_parent: Option<types::NodeSlot>,
    slot: types::NodeSlot,
    k: &[u8],
) -> bool {
    if !tree.is_present(slot) {
        return false;
    }
    let r = tree.node(slot);
    let taffy_slot = SlotId(slot as u32);
    r.parent() == Some(parent_idx)
        && r.taffy == taffy_slot
        && !r.has_inline_transition()
        && r.cold.get().is_none()
        && r.key.as_deref().is_some_and(|rk| short_bytes_eq(rk.as_bytes(), k))
        && taffy.can_reuse(r.id.0, taffy_slot)
        && node_prep::in_commit_scope(tree, scope_parent, slot)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn find_keyed_root_miss(
    el: &El,
    index: usize,
    k: &[u8],
    parent_idx: usize,
    scope_parent: Option<types::NodeSlot>,
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    path_buf: &mut String,
) -> Option<types::NodeSlot> {
    let prev_len = path_buf.len();
    push_segment(path_buf, el.key.as_deref(), index);
    let cand = tree
        .path_ids
        .get(path_buf.as_str())
        .and_then(|id| tree.node_index.get(id))
        .filter(|&s| keyed_slot_matches(tree, taffy, parent_idx, scope_parent, s, k));
    path_buf.truncate(prev_len);
    cand
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn match_plain_root_with_ctx<const IS_VIRTUAL: bool, const IN_CONTAINER: bool>(
    el: &El,
    index: usize,
    hint_slot: Option<types::NodeSlot>,
    expected_inline_cold: u8,
    ctx: &PlainChildCtx,
    mut reuse_run: Option<&mut ReuseRun>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(types::NodeSlot, bool, bool, types::NodeFlags)> {
    let scope_parent = if IN_CONTAINER { None } else { t.memo_ctx.scope_parent };
    let (slot, old_text) = match el.key.as_bytes() {
        Some(k) => {
            let hit = hint_slot.and_then(|h| {
                if !t.tree.is_present(h) { return None; }
                let r = t.tree.node(h);
                let taffy_slot = SlotId(h as u32);
                if r.parent() != Some(ctx.parent_idx)
                    || r.taffy != taffy_slot
                    || r.has_inline_transition()
                    || !r.key.as_deref().is_some_and(|rk| short_bytes_eq(rk.as_bytes(), k))
                    || !t.taffy.can_reuse(r.id.0, taffy_slot)
                    || !node_prep::in_commit_scope(t.tree, scope_parent, h)
                {
                    return None;
                }
                split_plain_extra(r).map(|tn| (h, tn.map(|x| &*x.spec)))
            });
            let (found, text) = if let Some(pair) = hit {
                pair
            } else {
                if let Some(run) = reuse_run.as_deref_mut() {
                    run.flush(t.taffy);
                }
                let f = find_keyed_root_miss(el, index, k, ctx.parent_idx, scope_parent, t.tree, t.taffy, t.path_buf)?;
                (f, split_plain_extra(t.tree.node(f))?.map(|x| &*x.spec))
            };
            #[cfg(debug_assertions)]
            {
                debug_assert!(node_prep::in_commit_scope(t.tree, t.memo_ctx.scope_parent, found));
                debug_assert_eq!(t.tree.node(ctx.parent_idx).path.as_str(), t.path_buf.as_str());
                debug_assert!(el.key.as_deref().is_some_and(|ks| {
                    keyed_path_matches(t.tree.node(found).path.as_str(), t.path_buf, ks)
                }));
            }
            (found, text)
        }
        None => {
            let tree = &*t.tree;
            let cand = if IN_CONTAINER {
                hint_slot?
            } else {
                hint_slot.or_else(|| (index == 0).then(|| tree.first_present_child(ctx.parent_idx)).flatten())?
            };
            if !tree.is_present(cand) {
                return None;
            }
            let old_root = tree.node(cand);
            let taffy_slot = SlotId(cand as u32);
            if old_root.parent() != Some(ctx.parent_idx)
                || old_root.taffy != taffy_slot
                || old_root.key.is_some()
                || old_root.has_inline_transition()
                || !t.taffy.can_reuse(old_root.id.0, taffy_slot)
                || !node_prep::in_commit_scope(tree, scope_parent, cand)
                || !unkeyed_path_matches(old_root.path.as_str(), t.path_buf, index)
            {
                return None;
            }
            debug_assert!(node_prep::in_commit_scope(tree, t.memo_ctx.scope_parent, cand));
            (cand, split_plain_extra(old_root)?.map(|x| &*x.spec))
        }
    };
    let old_root = t.tree.node(slot);
    let mut root_flags = ctx.base_root_flags;
    let whole_col = el.style.whole_rows_column();
    if whole_col {
        root_flags.set(types::NodeFlags::IN_WHOLE_ROWS, true);
    }
    if IS_VIRTUAL {
        root_flags.set(types::NodeFlags::VIRTUAL_LIST, true);
    }
    plain_node_matches::<true, IS_VIRTUAL, true>(
        el, old_root, old_text, expected_inline_cold, ContentCheck::Unchecked, root_flags,
        ctx.motion, ctx.hw_idx, ctx.lang_idx, ctx.scale_bits, ctx.foreground, t.taffy, &t.tree.tables,
    ).then_some((
        slot,
        el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT),
        ctx.parent_in_whole_rows || whole_col,
        old_root.flags,
    ))
}

#[inline]
fn build_standalone_ctx(
    el: &El,
    at: Place,
    is_virtual: bool,
    t: &FlattenTarget<'_, '_>,
) -> Option<(PlainChildCtx, u8)> {
    let parent_idx = at.parent?;
    if at.parent_sx.is_some()
        || !t.memo_ctx.committing
        || el.cold.has_memo()
        || t.memo_ctx.frozen_texts.is_some_and(|m| !m.is_empty())
        || t.tree.present_count() == 0
    {
        return None;
    }
    let expected_inline_cold = if is_virtual {
        0
    } else {
        let (f, o) = el.cold.plain_instant_motion()?;
        types::NodeLayoutFlags::encode_instant_motion(f, o)
    };
    let ctx = PlainChildCtx::new(
        parent_idx, t.tree.get_node(parent_idx)?, at.in_row, at.motion, t.scale.to_bits(),
        t.memo_ctx.foreground, false, t.taffy.is_full_flattening(),
    )?;
    Some((ctx, expected_inline_cold))
}

/// Validates that `el` at `at` matches an unused live present slot under `parent_idx` in place
/// on `t.tree`, probing `hint_slot` first and re-syncing via `path_ids` + `node_index` on keyed
/// mismatches (e.g. head insertions, removals, or swaps) with zero heap allocations.
#[inline]
pub(super) fn match_plain_root(
    el: &El,
    at: Place,
    is_virtual: bool,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<MatchedPlainRoot> {
    let (ctx, expected_inline_cold) = build_standalone_ctx(el, at, is_virtual, t)?;
    let (slot, new_vm, _, old_flags) = if is_virtual {
        match_plain_root_with_ctx::<true, false>(el, at.index, hint_slot, expected_inline_cold, &ctx, None, t)?
    } else {
        match_plain_root_with_ctx::<false, false>(el, at.index, hint_slot, expected_inline_cold, &ctx, None, t)?
    };
    Some(MatchedPlainRoot {
        parent_idx: ctx.parent_idx,
        slot,
        new_vm,
        is_virtual,
        needs_touch: slot_needs_touch(old_flags, new_vm),
    })
}

/// Refreshes `REBUILT`/`REPAINTED` and `VIRTUAL_MOUNT` on an in-place plain-reused slot only when
/// those flags actually differ (zero writes on steady-state reuse).
#[inline]
pub(super) fn touch_reused_plain_slot(
    tree: &mut types::TreeState,
    slot: types::NodeSlot,
    virtual_mount: bool,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
) {
    let n = tree.node(slot);
    let vm_changed = n.virtual_mount() != virtual_mount;
    let marks_changed = !n.rebuilt() || n.repainted();
    if vm_changed || marks_changed {
        tree.record_commit_flags(slot, undo, vm_changed.then_some(delta));
        let n = tree.node_mut(slot);
        n.flags.set(types::NodeFlags::REBUILT, true);
        n.flags.set(types::NodeFlags::REPAINTED, false);
        n.set_virtual_mount(virtual_mount);
    }
}

/// Fast-path same-slot reuse called inside `PlainContainerFrame` with hoisted `ctx` and batched `reuse_run`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn try_reuse_plain_in_container_owned(
    el: &mut El,
    index: usize,
    hint_slot: Option<types::NodeSlot>,
    expected_inline_cold: u8,
    ctx: &PlainChildCtx,
    reuse_run: &mut ReuseRun,
    patch_undo: &mut PendingUndoGuard,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<source::DoneNode> {
    let (oi, new_vm, root_wh, root_flags) = match_plain_root_with_ctx::<false, true>(
        el, index, hint_slot, expected_inline_cold, ctx, Some(reuse_run), t,
    )?;
    let m = slot::match_plain_children(el, oi, new_vm, root_wh, root_flags, ctx, Some(ctx.allow_defer_patch), t.tree, t.taffy)?;
    Some(slot::commit_plain_match(&m, el.children.len(), ctx, Some(reuse_run), Some(patch_undo), t, |k| el.children[k].text.take()))
}

/// Borrowed counterpart of [`try_reuse_plain_in_container_owned`].
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn try_reuse_plain_in_container_ref(
    el: &El,
    index: usize,
    hint_slot: Option<types::NodeSlot>,
    expected_inline_cold: u8,
    ctx: &PlainChildCtx,
    reuse_run: &mut ReuseRun,
    patch_undo: &mut PendingUndoGuard,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<source::DoneNode> {
    let (oi, new_vm, root_wh, root_flags) = match_plain_root_with_ctx::<false, true>(
        el, index, hint_slot, expected_inline_cold, ctx, Some(reuse_run), t,
    )?;
    let m = slot::match_plain_children(el, oi, new_vm, root_wh, root_flags, ctx, Some(ctx.allow_defer_patch), t.tree, t.taffy)?;
    Some(slot::commit_plain_match(&m, el.children.len(), ctx, Some(reuse_run), Some(patch_undo), t, |k| el.children[k].text.clone()))
}

/// Opportunistically reuses an unchanged keyed or unkeyed positional plain leaf or 1-level
/// wrapper->leaf subtree in place on `t.tree`, skipping path hashing, Taffy reconciliation, text
/// preparation, and `apply`/`PaintKeep` diffing while failing closed on any non-plain element,
/// mismatched or `modal` handler, cold metadata, or inherited change.
///
/// Inside an active `DeferTextPatchGuard` pass, a 1-level row whose only change is plain leaf
/// text content on `DEFERRED_OFFSCREEN` children is also reused by patching [`types::NodeText`]
/// in place.
#[inline]
#[doc(hidden)] pub fn try_reuse_plain_same_slot(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    try_reuse_plain_same_slot_hint(el, at, None, t).map(|d| (d.slot, d.dirty))
}

#[inline]
fn match_plain_standalone(
    el: &El,
    at: Place,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(slot::PlainMatch, PlainChildCtx)> {
    let child_len = el.children.len();
    if child_len > MAX_PLAIN_REUSE_CHILDREN || (child_len > 0 && el.text.is_some()) {
        return None;
    }
    let (ctx, expected_inline_cold) = build_standalone_ctx(el, at, false, t)?;
    let (oi, new_vm, root_wh, root_flags) = match_plain_root_with_ctx::<false, false>(
        el, at.index, hint_slot, expected_inline_cold, &ctx, None, t,
    )?;
    let m = slot::match_plain_children(el, oi, new_vm, root_wh, root_flags, &ctx, None, t.tree, t.taffy)?;
    Some((m, ctx))
}

#[inline]
pub(super) fn try_reuse_plain_same_slot_hint(
    el: &El,
    at: Place,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<source::DoneNode> {
    let (m, ctx) = match_plain_standalone(el, at, hint_slot, t)?;
    Some(slot::commit_plain_match(&m, el.children.len(), &ctx, None, None, t, |k| el.children[k].text.clone()))
}

/// Owned counterpart of [`try_reuse_plain_same_slot_hint`] that moves
/// [`crate::cold::SharedBox<TextSpec>`] payloads out of `el.children` when patching dirty
/// `DEFERRED_OFFSCREEN` leaves, avoiding a `TextSpec` / string clone when uniquely owned. Leaves
/// `el` untouched when returning `None`.
#[inline]
pub(super) fn try_reuse_plain_same_slot_owned_hint(
    el: &mut El,
    at: Place,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<source::DoneNode> {
    let (m, ctx) = match_plain_standalone(el, at, hint_slot, t)?;
    Some(slot::commit_plain_match(&m, el.children.len(), &ctx, None, None, t, |k| el.children[k].text.take()))
}

#[cfg(test)]
mod tests {
    use rune_layout::{Dimension, LayoutEngine, LayoutStyle};

    use super::defer_patch::opt_bytes_eq;
    use super::{ContentCheck, TextMatch, defer_patch, short_bytes_eq};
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
            assert_eq!(defer_patch::match_plain_text(&same, old, is_def, false, ContentCheck::Unchecked, scale_bits, None), TextMatch::Equal);
            assert_eq!(defer_patch::match_plain_text(&same, old, is_def, false, ContentCheck::KnownEqual, scale_bits, None), TextMatch::Equal);
            assert_eq!(defer_patch::match_plain_text(&diff, old, is_def, false, ContentCheck::Unchecked, scale_bits, None), TextMatch::Mismatch);
        }
        assert_eq!(defer_patch::match_plain_text(&diff, &old_deferred, true, false, ContentCheck::KnownDifferDefer, scale_bits, None), TextMatch::DeferPatch);
        assert_eq!(defer_patch::match_plain_text(&diff, &old_keyed, false, false, ContentCheck::KnownDifferDefer, scale_bits, None), TextMatch::Mismatch);

        let mut trunc = TextSpec::new(TextStr::from("beta"));
        trunc.truncate = true;
        assert_eq!(defer_patch::match_plain_text(&trunc, &old_deferred, true, false, ContentCheck::KnownDifferDefer, scale_bits, None), TextMatch::Mismatch);

        let mut wrapped_same = TextSpec::new(TextStr::from("alpha"));
        wrapped_same.wrap = true;
        assert_eq!(defer_patch::match_plain_text(&wrapped_same, &old_keyed, false, false, ContentCheck::KnownEqual, scale_bits, None), TextMatch::Mismatch);

        for (sample, has_break) in [
            ("R12C34", false),
            ("Item 00000 - amber lantern orchard quiet harbor", false),
            ("line1\nline2", true),
            ("line1\rline2", true),
            ("line1\u{000b}line2", true),
            ("Item 00000 - amber\u{2028}lantern orchard quiet", true),
            ("Item 00000 - amber\u{2029}lantern orchard quiet", true),
        ] {
            let mut old_tr = TextSpec::new(TextStr::from(sample));
            old_tr.truncate = true;
            old_tr.set_shape(Some((scale_bits, 7)));
            let mut new_tr = TextSpec::new(TextStr::from(sample));
            new_tr.truncate = true;
            let expected = if has_break { TextMatch::Mismatch } else { TextMatch::Equal };
            for check in [ContentCheck::Unchecked, ContentCheck::KnownEqual] {
                assert_eq!(defer_patch::match_plain_text(&new_tr, &old_tr, false, !has_break, check, scale_bits, None), expected, "sample={sample:?} check={check:?}");
                assert_eq!(defer_patch::match_plain_text(&new_tr, &old_tr, false, false, check, scale_bits, None), expected, "uncached sample={sample:?} check={check:?}");
            }
            old_tr.wrap = true;
            new_tr.wrap = true;
            assert_eq!(defer_patch::match_plain_text(&new_tr, &old_tr, false, false, ContentCheck::KnownEqual, scale_bits, None), TextMatch::Equal, "wrapped sample={sample:?}");
        }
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
        for (new_in, old_in) in [(true, false), (false, true), (true, true)] {
            for old_def in [false, true] {
                let new_t = make("", new_in, None);
                let old_t = make("alpha", old_in, Some(old_def));
                for check in [ContentCheck::Unchecked, ContentCheck::KnownEqual, ContentCheck::KnownDifferDefer] {
                    assert_eq!(defer_patch::match_plain_text(&new_t, &old_t, old_def, false, check, scale_bits, None), TextMatch::Mismatch);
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

    #[test]
    fn reuse_run_batches_contiguous_and_flushes_gaps_and_root() {
        let mut st = LayoutEngine::with_capacity(0);
        st.begin_commit();
        for i in 0..8u32 {
            let m = st.begin_children();
            st.sync_node((i + 1) as u64, i, LayoutStyle::default(), None, false, m, false);
        }
        st.finish_flatten();
        st.begin_commit();
        let mut run = super::ReuseRun::default();
        run.push_range(0, 2, &mut st);
        run.push_range(2, 1, &mut st);
        // Buffered, not yet mounted in LayoutEngine.
        assert!(!st.is_used_this_commit(1));
        // Gap triggers flush of 0..3.
        run.push_range(5, 2, &mut st);
        for i in 0..3u32 {
            assert!(st.is_used_this_commit((i + 1) as u64));
        }
        assert!(!st.is_used_this_commit(6));
        // Contiguous root prepend flushes 4..7 together.
        run.flush_with_root(rune_layout::SlotId(4), &mut st);
        for i in 4..7u32 {
            assert!(st.is_used_this_commit((i + 1) as u64));
        }
        assert!(!st.is_used_this_commit(4));
        assert!(!st.is_used_this_commit(8));
        // Non-contiguous root prepend flushes 7 and root 3 separately.
        let mut run2 = super::ReuseRun::default();
        run2.push_range(7, 1, &mut st);
        run2.flush_with_root(rune_layout::SlotId(3), &mut st);
        assert!(st.is_used_this_commit(4) && st.is_used_this_commit(8));
    }
}
