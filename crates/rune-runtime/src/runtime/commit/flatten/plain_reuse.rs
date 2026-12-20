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

mod cold;
#[doc(hidden)] pub mod container;
mod ctx;
mod defer_patch;

#[doc(hidden)] pub use cold::{is_plain_virtual_container, unkeyed_path_matches};
#[doc(hidden)] pub use ctx::{can_coalesce_keyed_parent, is_plain_reuse_parent};
use ctx::PlainParentCtx;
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

#[inline(always)]
fn plain_handlers_match(
    el: &crate::cold::Cold<crate::el::Handlers>,
    old: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    (el.is_empty() && old.is_empty()) || cold::plain_handlers_match_slow(el, old)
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
        && (crate::el::VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold)
            || cold::plain_vis_box_paint_eq_slow(a, b))
}

const PLAIN_OLD_FLAGS_IGNORE: u32 = types::NodeFlags::EPOCH_IGNORE
    | types::NodeFlags::SCALE_TRACK
    | types::NodeFlags::GROUP_FADE
    | types::NodeFlags::DEFERRED_OFFSCREEN;

#[derive(Clone, Copy)]
enum PrecheckedText<'a> {
    Unchecked,
    None,
    Same(&'a TextSpec, &'a TextSpec),
    Defer(&'a TextSpec, &'a TextSpec),
}

#[inline]
fn plain_node_matches(
    el: &El,
    old: &Node,
    ctx: &PlainParentCtx,
    expected_flags: types::NodeFlags,
    prechecked_text: PrecheckedText<'_>,
    is_root: bool,
    taffy: &LayoutEngine,
) -> bool {
    debug_assert!(!old.is_moved_stub() && old.cold.get().is_none());
    debug_assert!(!is_root || !el.cold.has_memo());
    debug_assert_ne!(ctx.hw_idx, types::NodeTables::OVERFLOW);
    debug_assert_ne!(ctx.lang_idx, types::NodeTables::OVERFLOW);
    debug_assert_ne!(ctx.motion_idx, types::NodeTables::OVERFLOW);
    let is_virtual = is_root && expected_flags.has(types::NodeFlags::VIRTUAL_LIST);
    let cold_ok = if el.cold.0.is_none() || is_virtual {
        !old.layout_flags.has_inline_cold()
    } else {
        cold::plain_motion_matches_slow(old.layout_flags, &el.cold)
    };
    if !cold_ok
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
    if el_flags != crate::el::ElFlags::default()
        || (old.flags.0 & !PLAIN_OLD_FLAGS_IGNORE) != expected_flags.0
        || ((old.hover_within_idx ^ ctx.hw_idx)
            | (old.lang_idx ^ ctx.lang_idx)
            | (old.motion_idx ^ ctx.motion_idx))
            != 0
        || !plain_vis_eq(&el.vis, &old.vis)
    {
        return false;
    }
    match prechecked_text {
        PrecheckedText::None => {}
        PrecheckedText::Unchecked => match (el.text.as_deref(), old.text()) {
            (None, None) => {}
            (Some(new_t), Some(old_t)) => {
                if defer_patch::match_plain_text(
                    new_t,
                    old_t,
                    old.deferred_offscreen(),
                    ContentCheck::Unchecked,
                    ctx.scale_bits,
                    ctx.foreground,
                ) != TextMatch::Equal
                {
                    return false;
                }
            }
            _ => return false,
        },
        PrecheckedText::Same(new_t, old_t) => {
            if defer_patch::match_plain_text(
                new_t,
                old_t,
                old.deferred_offscreen(),
                ContentCheck::KnownEqual,
                ctx.scale_bits,
                ctx.foreground,
            ) != TextMatch::Equal
            {
                return false;
            }
        }
        PrecheckedText::Defer(new_t, old_t) => {
            if defer_patch::match_plain_text(
                new_t,
                old_t,
                old.deferred_offscreen(),
                ContentCheck::KnownDifferDefer,
                ctx.scale_bits,
                ctx.foreground,
            ) != TextMatch::DeferPatch
            {
                return false;
            }
        }
    }
    taffy.can_reuse(old.id.0, old.taffy) && {
        let old_style = taffy.style(old.taffy);
        el.style.bits_eq(old_style) || cold::layout_style_eq_slow(&el.style, old_style)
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

#[inline(always)]
fn cursor_matches_key(
    old_nodes: &[Node],
    oi: usize,
    key: &[u8],
    parent_id: NodeId,
) -> Option<(usize, usize)> {
    let r = old_nodes.get(oi)?;
    if r.is_moved_stub()
        || r.cold.get().is_some()
        || r.has_inline_transition()
        || !r
            .key
            .as_deref()
            .is_some_and(|rk| short_bytes_eq(rk.as_bytes(), key))
    {
        return None;
    }
    let pi = r.parent()?;
    let p = old_nodes.get(pi)?;
    (!p.is_moved_stub() && p.text().is_none() && p.id == parent_id).then_some((oi, pi))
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
    if (!is_virtual && el.cold.plain_instant_motion().is_none()) || el.cold.has_memo() {
        return None;
    }
    let ctx = PlainParentCtx::from_place(at, t)?;
    match_plain_root_with_ctx(el, at.index, is_virtual, &ctx, t)
}

#[inline]
fn match_plain_root_with_ctx(
    el: &El,
    index: usize,
    is_virtual: bool,
    ctx: &PlainParentCtx,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<MatchedPlainRoot> {
    debug_assert!((is_virtual || el.cold.plain_instant_motion().is_some()) && !el.cold.has_memo());
    let old_limit = ctx.old_limit;
    let key = el.key.as_bytes();
    let cursor_oi = t.memo_ctx.old_cursor;
    let (oi, old_parent_idx) = match key {
        Some(k) => {
            let matched = if let Some(pair) =
                cursor_matches_key(&t.memo_ctx.old_nodes[..old_limit], cursor_oi, k, ctx.parent_id)
            {
                pair
            } else {
                cold::resync_keyed_root_slow(
                    el.key.as_deref(),
                    k,
                    index,
                    old_limit,
                    ctx.parent_id,
                    t,
                )?
            };
            #[cfg(debug_assertions)]
            {
                let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
                debug_assert_eq!(old_nodes[matched.1].path.as_str(), t.path_buf.as_str());
                debug_assert!(el.key.as_deref().is_some_and(|ks| {
                    cold::keyed_path_matches(old_nodes[matched.0].path.as_str(), t.path_buf, ks)
                }));
            }
            matched
        }
        None => cold::match_unkeyed_root_slow(
            &t.memo_ctx.old_nodes[..old_limit],
            cursor_oi,
            t.path_buf.as_str(),
            ctx.parent_id,
            ctx.parent_is_virtual,
            index,
        )?,
    };
    let old_root = &t.memo_ctx.old_nodes[oi];
    let root_in_whole_rows = ctx.parent_in_whole_rows || el.style.whole_rows_column();
    let mut root_flags = ctx.root_base_flags;
    root_flags.set(types::NodeFlags::IN_WHOLE_ROWS, root_in_whole_rows);
    if is_virtual {
        root_flags.set(types::NodeFlags::VIRTUAL_LIST, true);
    }
    if !plain_node_matches(
        el,
        old_root,
        ctx,
        root_flags,
        PrecheckedText::Unchecked,
        true,
        t.taffy,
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
        && ctx.can_coalesce_keyed.unwrap_or_else(|| {
            can_coalesce_keyed_parent(&t.nodes[ctx.parent_idx], t.taffy)
        });
    Some(MatchedPlainRoot {
        parent_idx: ctx.parent_idx,
        oi,
        old_root_parent: Some(old_parent_idx),
        root_flags,
        new_vm,
        is_virtual,
        root_in_whole_rows,
        can_coalesce_parent,
        hw_idx: ctx.hw_idx,
        lang_idx: ctx.lang_idx,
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

#[inline(always)]
fn child_slot_matches_identity(child: &El, old_child: &Node, oi: usize) -> bool {
    child.children.is_empty()
        && !old_child.is_moved_stub()
        && old_child.parent() == Some(oi)
        && old_child.cold.get().is_none()
        && !old_child.has_inline_transition()
        && opt_bytes_eq(old_child.key.as_deref().map(str::as_bytes), child.key.as_bytes())
}

#[inline(always)]
fn precheck_child_text<'a>(
    child: &'a El,
    old_child: &'a Node,
    old_root_taffy: SlotId,
    lang_idx: u8,
    taffy: &LayoutEngine,
    allow_defer_patch: &mut Option<bool>,
) -> Option<(PrecheckedText<'a>, bool)> {
    match (child.text.as_deref(), old_child.text()) {
        (None, None) => Some((PrecheckedText::None, false)),
        (Some(nt), Some(ot)) => {
            if nt.content_eq(ot) {
                Some((PrecheckedText::Same(nt, ot), false))
            } else if defer_patch::can_patch_child(
                child,
                old_child,
                old_root_taffy,
                lang_idx,
                taffy,
                allow_defer_patch,
            ) {
                Some((PrecheckedText::Defer(nt, ot), true))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[inline]
fn match_plain_same_slot(
    el: &El,
    index: usize,
    ctx: &PlainParentCtx,
    mut allow_defer_patch: Option<bool>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(MatchedPlainRoot, u8)> {
    let child_len = el.children.len();
    if child_len > MAX_PLAIN_REUSE_CHILDREN || (child_len > 0 && el.text.is_some()) {
        return None;
    }
    let matched = match_plain_root_with_ctx(el, index, false, ctx, t)?;
    let oi = matched.oi;
    let end = oi.checked_add(1 + child_len)?;
    if end > ctx.old_limit {
        return None;
    }
    let old_nodes = &t.memo_ctx.old_nodes[..ctx.old_limit];
    if end < ctx.old_limit && old_nodes[end].parent().is_some_and(|p| p >= oi) {
        return None;
    }
    let mut patch_mask: u8 = 0;
    if child_len == 1 {
        let child = &el.children[0];
        let old_child = &old_nodes[oi + 1];
        if !child_slot_matches_identity(child, old_child, oi) {
            return None;
        }
        let (prechecked, is_defer) = precheck_child_text(
            child,
            old_child,
            old_nodes[oi].taffy,
            ctx.lang_idx,
            t.taffy,
            &mut allow_defer_patch,
        )?;
        patch_mask = u8::from(is_defer);
        let mut child_flags = ctx.child_base_flags;
        child_flags.set(
            types::NodeFlags::IN_WHOLE_ROWS,
            matched.root_in_whole_rows || child.style.whole_rows_column(),
        );
        if !plain_node_matches(child, old_child, ctx, child_flags, prechecked, false, t.taffy) {
            return None;
        }
        debug_assert_eq!(
            old_child.path.as_str(),
            node_path(old_nodes[oi].path.as_str(), child.key.as_deref(), 0).as_str()
        );
    } else if child_len > 1 {
        let mut prechecked = [PrecheckedText::None; MAX_PLAIN_REUSE_CHILDREN];
        // Fast pre-check over child identity and text content so 1-dirty-leaf rows (e.g. steady
        // child 0 + mutated child 1) bail before comparing styles on unchanged earlier children.
        for (k, child) in el.children.iter().enumerate() {
            let old_child = &old_nodes[oi + 1 + k];
            if !child_slot_matches_identity(child, old_child, oi) {
                return None;
            }
            let (text_state, is_defer) = precheck_child_text(
                child,
                old_child,
                old_nodes[oi].taffy,
                ctx.lang_idx,
                t.taffy,
                &mut allow_defer_patch,
            )?;
            prechecked[k] = text_state;
            if is_defer {
                patch_mask |= 1u8 << k;
            }
        }
        let mut child_flags = ctx.child_base_flags;
        for (k, child) in el.children.iter().enumerate() {
            child_flags.set(
                types::NodeFlags::IN_WHOLE_ROWS,
                matched.root_in_whole_rows || child.style.whole_rows_column(),
            );
            let old_child = &old_nodes[oi + 1 + k];
            if !plain_node_matches(
                child,
                old_child,
                ctx,
                child_flags,
                prechecked[k],
                false,
                t.taffy,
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
fn commit_plain_same_slot(
    matched: MatchedPlainRoot,
    span_len: usize,
    patch_mask: u8,
    ctx: &PlainParentCtx,
    t: &mut FlattenTarget<'_, '_>,
    take_spec: impl FnMut(usize) -> Option<crate::cold::SharedBox<TextSpec>>,
) -> (SlotId, bool) {
    let old_start = matched.oi;
    let (new_start, root_taffy) = move_plain_same_slot(matched, span_len, t);
    if patch_mask != 0 {
        defer_patch::apply_patch_mask(
            t.nodes, t.memo_ctx.old_nodes, t.taffy, old_start, new_start, patch_mask,
            ctx.scale_bits, ctx.foreground, take_spec,
        );
    }
    (root_taffy, false)
}

#[inline]
fn standalone_plain_ctx(el: &El, at: Place, t: &FlattenTarget<'_, '_>) -> Option<PlainParentCtx> {
    if el.children.len() > MAX_PLAIN_REUSE_CHILDREN
        || (!el.children.is_empty() && el.text.is_some())
        || el.cold.plain_instant_motion().is_none()
        || el.cold.has_memo()
    {
        return None;
    }
    PlainParentCtx::from_place(at, t)
}

#[inline]
pub(super) fn try_reuse_plain_same_slot_with_ctx(
    el: &El,
    index: usize,
    ctx: &PlainParentCtx,
    allow_defer_patch: bool,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let (matched, patch_mask) = match_plain_same_slot(el, index, ctx, Some(allow_defer_patch), t)?;
    Some(commit_plain_same_slot(
        matched,
        1 + el.children.len(),
        patch_mask,
        ctx,
        t,
        |k| el.children[k].text.clone(),
    ))
}

#[inline]
pub(super) fn try_reuse_plain_same_slot_owned_with_ctx(
    el: &mut El,
    index: usize,
    ctx: &PlainParentCtx,
    allow_defer_patch: bool,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let (matched, patch_mask) = match_plain_same_slot(el, index, ctx, Some(allow_defer_patch), t)?;
    Some(commit_plain_same_slot(
        matched,
        1 + el.children.len(),
        patch_mask,
        ctx,
        t,
        |k| el.children[k].text.take(),
    ))
}

#[inline]
#[doc(hidden)] pub fn try_reuse_plain_same_slot(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let ctx = standalone_plain_ctx(el, at, t)?;
    let (matched, patch_mask) = match_plain_same_slot(el, at.index, &ctx, None, t)?;
    Some(commit_plain_same_slot(
        matched,
        1 + el.children.len(),
        patch_mask,
        &ctx,
        t,
        |k| el.children[k].text.clone(),
    ))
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
    let ctx = standalone_plain_ctx(el, at, t)?;
    let (matched, patch_mask) = match_plain_same_slot(el, at.index, &ctx, None, t)?;
    Some(commit_plain_same_slot(
        matched,
        1 + el.children.len(),
        patch_mask,
        &ctx,
        t,
        |k| el.children[k].text.take(),
    ))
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
    fn flatten_none_text_dir_matches_step_text_dir() {
        use crate::el::{Flow, TextDir, TextDirEvent, step_text_dir};
        let all = [
            TextDir::Auto,
            TextDir::Fixed(Flow::Ltr),
            TextDir::Fixed(Flow::Rtl),
            TextDir::Plaintext(None),
            TextDir::Plaintext(Some(Flow::Ltr)),
            TextDir::Plaintext(Some(Flow::Rtl)),
            TextDir::ByteOrder,
        ];
        for dir in all {
            assert_eq!(
                defer_patch::flatten_none_text_dir(dir),
                step_text_dir(dir, TextDirEvent::Flatten(None)),
                "dir={dir:?}"
            );
        }
    }

    #[test]
    fn match_plain_text_display_projection_style_ref_reveal_and_tail_fields() {
        use crate::el::{Align, Flow, RevealUnit, TextDir};
        use crate::tok::TextStyle;
        use crate::{Color, TextCase};

        let scale_bits = 1.0f32.to_bits();
        let make_old = || {
            let mut s = TextSpec::new(TextStr::from_static("hello"));
            s.set_shape(Some((scale_bits, 7)));
            s
        };
        let old = make_old();
        let base = TextSpec::new(TextStr::from_static("hello"));
        let check = |new_t: &TextSpec, old_t: &TextSpec, fg: Option<Color>| {
            defer_patch::match_plain_text(new_t, old_t, false, ContentCheck::KnownEqual, scale_bits, fg)
        };
        assert_eq!(check(&base, &old, None), TextMatch::Equal);

        // `has_display_projection` via inline `TextFlags::case` and via `TextCold::case_ranges`.
        let mut upper = base.clone();
        upper.set_case(Some(TextCase::Uppercase));
        assert_eq!(check(&upper, &old, None), TextMatch::Mismatch);
        let mut upper_old = make_old();
        upper_old.set_case(Some(TextCase::Uppercase));
        assert_eq!(check(&base, &upper_old, None), TextMatch::Mismatch);
        let mut cold_proj = base.clone();
        cold_proj.cold.case_ranges.push((0, 2, TextCase::Uppercase));
        assert_eq!(check(&cold_proj, &old, None), TextMatch::Mismatch);

        // `INPUT_PLAIN_CONTENT` rejects plain text match.
        let mut input_plain = base.clone();
        input_plain.set_input_plain_content(true);
        assert_eq!(check(&input_plain, &old, None), TextMatch::Mismatch);
        let mut input_plain_old = make_old();
        input_plain_old.set_input_plain_content(true);
        assert_eq!(check(&base, &input_plain_old, None), TextMatch::Mismatch);

        // `style_ref` mismatch hits `style_matches_ref_slow` and fails closed.
        let mut styled_new = base.clone();
        styled_new.set_style(TextStyle::new(15.0, 600.0));
        assert_eq!(check(&styled_new, &old, None), TextMatch::Mismatch);

        // `reveal` fast path (`-1.0`) and cold fallback (`-2.0`, `±0.0`, positive, `NaN`).
        for (nr, or, expect) in [
            (-2.0f32, -2.0f32, TextMatch::Equal),
            (-2.0, -1.0, TextMatch::Mismatch),
            (-0.0, -0.0, TextMatch::Mismatch),
            (0.0, 0.0, TextMatch::Mismatch),
            (0.25, 0.25, TextMatch::Mismatch),
            (f32::NAN, f32::NAN, TextMatch::Equal),
        ] {
            let mut n = base.clone();
            let mut o = make_old();
            n.reveal = nr;
            o.reveal = or;
            assert_eq!(check(&n, &o, None), expect, "nr={nr:?} or={or:?}");
        }

        // Direction flattening (`Fixed` -> `Auto`, `Plaintext(Some(_))` -> `Plaintext(None)`).
        let mut fixed_rtl = base.clone();
        fixed_rtl.set_dir(TextDir::Fixed(Flow::Rtl));
        assert_eq!(check(&fixed_rtl, &old, None), TextMatch::Equal);
        let mut pt_new = base.clone();
        pt_new.set_dir(TextDir::Plaintext(Some(Flow::Rtl)));
        assert_eq!(check(&pt_new, &old, None), TextMatch::Mismatch);
        let mut pt_old = make_old();
        pt_old.set_dir(TextDir::Plaintext(None));
        assert_eq!(check(&pt_new, &pt_old, None), TextMatch::Equal);

        // Inherited foreground applies only when not inked.
        let fg = Color::BLACK;
        assert_eq!(check(&base, &old, Some(fg)), TextMatch::Mismatch);
        let mut old_fg = make_old();
        old_fg.color = fg;
        assert_eq!(check(&base, &old_fg, Some(fg)), TextMatch::Equal);

        // Every branchless tail field rejects mismatches (and `redacted`/`selectable` reject `true`).
        let mutations: [fn(&mut TextSpec); 11] = [
            |t| t.max_lines = 2,
            |t| t.redacted = true,
            |t| t.selectable = true,
            |t| t.align = Align::Center,
            |t| t.wrap = true,
            |t| t.truncate = true,
            |t| t.truncate_fade = true,
            |t| t.justify = true,
            |t| t.exact_lines = true,
            |t| t.by_line = true,
            |t| t.reveal_unit = RevealUnit::Grapheme,
        ];
        for mutate in mutations {
            let mut n = base.clone();
            mutate(&mut n);
            assert_eq!(check(&n, &old, None), TextMatch::Mismatch);
        }
        let mut both_redacted_n = base.clone();
        let mut both_redacted_o = make_old();
        both_redacted_n.redacted = true;
        both_redacted_o.redacted = true;
        assert_eq!(check(&both_redacted_n, &both_redacted_o, None), TextMatch::Mismatch);
    }

    fn flatten_frame(
        tree: super::El,
        taffy: &mut super::LayoutEngine,
        tables: &mut super::types::NodeTables,
        path_ids: &mut super::HashMap<super::types::NodePath, super::NodeId>,
        next_id: &mut u64,
    ) -> Vec<super::Node> {
        taffy.begin_commit();
        let mut nodes = Vec::new();
        let mut path_buf = String::new();
        let mut old_nodes = Vec::new();
        let old_index = super::NodeIndex::default();
        let committed = super::HashMap::default();
        let mut memo_ctx = super::memo_reuse::MemoFlattenCtx {
            old_nodes: &mut old_nodes,
            old_present_len: 0,
            old_node_index: &old_index,
            old_cursor: 0,
            committing: true,
            committed: &committed,
            committed_lists: &committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: Vec::new(),
            reused: Vec::new(),
            path_ids,
            next_id,
            tables,
            prev_overrides: None,
            hidden_boxes: &[],
            foreground: None,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: None,
            frozen_applied: 0,
        };
        let mut target = super::FlattenTarget {
            path_buf: &mut path_buf,
            taffy,
            nodes: &mut nodes,
            scale: 1.0,
            memo_ctx: &mut memo_ctx,
        };
        let _ = super::super::flatten_with_buf(tree, super::Place::root(), &mut target);
        taffy.finish_flatten();
        taffy.compact_if_sparse(|idx, slot| {
            nodes[idx as usize].taffy = slot;
        });
        nodes
    }

    fn clone_parent_shell(src: &super::Node) -> super::Node {
        super::Node {
            id: src.id,
            path: src.path.clone(),
            key: src.key.clone(),
            handlers: src.handlers.clone(),
            cold: super::types::NodeColdSlot::default(),
            vis: src.vis.clone(),
            taffy: src.taffy,
            epoch: src.epoch,
            flags: src.flags,
            parent_idx: src.parent_idx,
            role_tag: src.role_tag,
            vis_flags: src.vis_flags,
            hover_within_idx: src.hover_within_idx,
            motion_idx: src.motion_idx,
            geom_flags: src.geom_flags,
            layout_flags: src.layout_flags,
            lang_idx: src.lang_idx,
        }
    }

    #[test]
    fn plain_parent_ctx_reflects_parent_state_and_motion_lookup() {
        use super::{
            FlattenTarget, HashMap, LayoutEngine, NodeId, NodeIndex, Place, PlainParentCtx,
            RowLayout, SlotId, Spring, memo_reuse, types,
        };
        use crate::GrowthSpec;
        use crate::el::{col, el};

        let mut taffy = LayoutEngine::with_capacity(16);
        let mut tables = types::NodeTables::default();
        let mut path_ids = HashMap::default();
        let mut next_id = 1u64;
        let tree = col().key("root").child(el().key("a"));
        let mut old_nodes = flatten_frame(tree, &mut taffy, &mut tables, &mut path_ids, &mut next_id);
        let mut nodes = vec![clone_parent_shell(&old_nodes[0])];
        let mut path_buf = old_nodes[0].path.as_str().to_owned();
        let old_index = NodeIndex::default();
        let committed = HashMap::default();
        let old_len = old_nodes.len();
        taffy.begin_commit();

        let custom = Spring::new(0.45, 0.1);
        let (custom_idx, _) = tables.intern_motion(custom);
        let uninterned = Spring::new(0.46, 0.1);

        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            old_nodes: &mut old_nodes,
            old_present_len: old_len,
            old_node_index: &old_index,
            old_cursor: 1,
            committing: true,
            committed: &committed,
            committed_lists: &committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: Vec::new(),
            reused: Vec::new(),
            path_ids: &mut path_ids,
            next_id: &mut next_id,
            tables: &mut tables,
            prev_overrides: None,
            hidden_boxes: &[],
            foreground: None,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: None,
            frozen_applied: 0,
        };
        let mut target = FlattenTarget {
            path_buf: &mut path_buf,
            taffy: &mut taffy,
            nodes: &mut nodes,
            scale: 1.0,
            memo_ctx: &mut memo_ctx,
        };

        let ctx = PlainParentCtx::new(0, custom, RowLayout::Free, &target).expect("valid parent");
        assert_eq!(ctx.motion_idx, custom_idx);
        assert_eq!(ctx.can_coalesce_keyed, Some(true));
        assert_eq!(ctx.child_base_flags.in_row(), RowLayout::Free);

        assert!(PlainParentCtx::new(0, uninterned, RowLayout::Free, &target).is_none());
        assert!(
            PlainParentCtx::new(0, Spring { duration: f32::NAN, bounce: 0.0 }, RowLayout::Free, &target)
                .is_none()
        );

        // Growth turns `Free` child row layout into `Snaps` and disables coalescing.
        target.nodes[0].cold_mut().rare_mut().growth = Some(Box::new(GrowthSpec::default()));
        let growth_ctx =
            PlainParentCtx::new(0, custom, RowLayout::Free, &target).expect("growth parent");
        assert_eq!(growth_ctx.child_base_flags.in_row(), RowLayout::Snaps);
        assert_eq!(growth_ctx.can_coalesce_keyed, Some(false));
        target.nodes[0].cold_mut().rare_mut().growth = None;

        // `INERT`, `INSTANT_CHANGES`, and `IN_WHOLE_ROWS` propagate into hoisted flags.
        target.nodes[0].flags.set(types::NodeFlags::INERT, true);
        target.nodes[0].flags.set(types::NodeFlags::INSTANT_CHANGES, true);
        target.nodes[0].flags.set(types::NodeFlags::IN_WHOLE_ROWS, true);
        let flagged = PlainParentCtx::new(0, custom, RowLayout::Free, &target).expect("flagged");
        assert!(flagged.root_base_flags.has(types::NodeFlags::INERT));
        assert!(flagged.root_base_flags.has(types::NodeFlags::INSTANT_CHANGES));
        assert!(flagged.parent_in_whole_rows);

        // Standalone `from_place` defers `can_coalesce_keyed` (no `taffy.style` read on `SlotId`).
        let saved_taffy = target.nodes[0].taffy;
        target.nodes[0].flags.set(types::NodeFlags::VIRTUAL_LIST, true);
        target.nodes[0].taffy = SlotId(999);
        let place = Place::child(0, 0, custom, RowLayout::Free, false);
        let lazy = PlainParentCtx::from_place(place, &target).expect("lazy virtual parent");
        assert_eq!(lazy.can_coalesce_keyed, None);
        assert!(lazy.parent_is_virtual);
        target.nodes[0].flags.set(types::NodeFlags::VIRTUAL_LIST, false);
        target.nodes[0].taffy = saved_taffy;

        // Precondition rejections: `committing`, `old_present_len`, `HIDDEN`, `OVERFLOW`, `NodeId(0)`.
        target.memo_ctx.committing = false;
        assert!(PlainParentCtx::new(0, custom, RowLayout::Free, &target).is_none());
        target.memo_ctx.committing = true;
        target.memo_ctx.old_present_len = 0;
        assert!(PlainParentCtx::new(0, custom, RowLayout::Free, &target).is_none());
        target.memo_ctx.old_present_len = old_len;
        target.nodes[0].flags.set(types::NodeFlags::HIDDEN, true);
        assert!(PlainParentCtx::new(0, custom, RowLayout::Free, &target).is_none());
        target.nodes[0].flags.set(types::NodeFlags::HIDDEN, false);
        target.nodes[0].hover_within_idx = types::NodeTables::OVERFLOW;
        assert!(PlainParentCtx::new(0, custom, RowLayout::Free, &target).is_none());
        target.nodes[0].hover_within_idx = types::NodeTables::NO_HOVER_WITHIN;
        target.nodes[0].id = NodeId(0);
        assert!(PlainParentCtx::new(0, custom, RowLayout::Free, &target).is_none());
    }

    #[test]
    fn match_plain_same_slot_single_and_multi_child_prechecked_text() {
        use super::{
            FlattenTarget, HashMap, LayoutEngine, Node, NodeIndex, PlainParentCtx, RowLayout,
            match_plain_same_slot, memo_reuse, types,
        };
        use crate::el::{col, el, text};

        let scale_bits = 1.0f32.to_bits();
        let mut taffy = LayoutEngine::with_capacity(32);
        let mut tables = types::NodeTables::default();
        let mut path_ids = HashMap::default();
        let mut next_id = 1u64;
        let tree = col()
            .key("root")
            .child(col().key("one_txt").child(text("alpha").key("t")))
            .child(col().key("one_box").child(el().key("b")))
            .child(
                col()
                    .key("two_txt")
                    .child(text("keep").key("a"))
                    .child(text("old").key("b")),
            );
        let mut old_nodes =
            flatten_frame(tree, &mut taffy, &mut tables, &mut path_ids, &mut next_id);
        // Indices: 0=root, 1=one_txt, 2=t, 3=one_box, 4=b, 5=two_txt, 6=a, 7=b.
        for &idx in &[2usize, 6, 7] {
            old_nodes[idx]
                .cold
                .text_mut()
                .unwrap()
                .spec
                .defer_shape_at_scale(scale_bits);
            old_nodes[idx].set_deferred_offscreen(true);
        }
        let mut nodes = vec![clone_parent_shell(&old_nodes[0])];
        let mut path_buf = old_nodes[0].path.as_str().to_owned();
        let old_index = NodeIndex::default();
        let committed = HashMap::default();
        let old_len = old_nodes.len();
        taffy.begin_commit();

        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            old_nodes: &mut old_nodes,
            old_present_len: old_len,
            old_node_index: &old_index,
            old_cursor: 1,
            committing: true,
            committed: &committed,
            committed_lists: &committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: Vec::new(),
            reused: Vec::new(),
            path_ids: &mut path_ids,
            next_id: &mut next_id,
            tables: &mut tables,
            prev_overrides: None,
            hidden_boxes: &[],
            foreground: None,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: None,
            frozen_applied: 0,
        };
        let mut target = FlattenTarget {
            path_buf: &mut path_buf,
            taffy: &mut taffy,
            nodes: &mut nodes,
            scale: 1.0,
            memo_ctx: &mut memo_ctx,
        };
        let ctx = PlainParentCtx::new(0, crate::tok::motion::DEFAULT, RowLayout::Free, &target)
            .expect("valid root ctx");

        // `child_len == 1`: `PrecheckedText::Same`.
        let one_same = col().key("one_txt").child(text("alpha").key("t"));
        assert_eq!(match_plain_same_slot(&one_same, 0, &ctx, Some(false), &mut target).map(|r| r.1), Some(0));

        // `child_len == 1`: `PrecheckedText::Defer` gated by `allow_defer_patch`.
        let one_diff = col().key("one_txt").child(text("beta").key("t"));
        assert!(match_plain_same_slot(&one_diff, 0, &ctx, Some(false), &mut target).is_none());
        assert_eq!(match_plain_same_slot(&one_diff, 0, &ctx, Some(true), &mut target).map(|r| r.1), Some(1));

        // `child_len == 1`: text-vs-non-text mismatch rejects.
        let one_wrong = col().key("one_txt").child(el().key("t"));
        assert!(match_plain_same_slot(&one_wrong, 0, &ctx, Some(true), &mut target).is_none());

        // `child_len == 1`: moved child stub rejects.
        let moved = Node::take_moved_inner(&mut target.memo_ctx.old_nodes[2], false);
        assert!(match_plain_same_slot(&one_same, 0, &ctx, Some(true), &mut target).is_none());
        target.memo_ctx.old_nodes[2] = moved;

        // `child_len == 1`: `PrecheckedText::None`.
        target.memo_ctx.old_cursor = 3;
        let one_box = col().key("one_box").child(el().key("b"));
        assert_eq!(match_plain_same_slot(&one_box, 1, &ctx, Some(false), &mut target).map(|r| r.1), Some(0));

        // `child_len == 2`: `PrecheckedText::Same` + `PrecheckedText::Defer` sets bit 1.
        target.memo_ctx.old_cursor = 5;
        let two_diff = col()
            .key("two_txt")
            .child(text("keep").key("a"))
            .child(text("new").key("b"));
        assert!(match_plain_same_slot(&two_diff, 2, &ctx, Some(false), &mut target).is_none());
        assert_eq!(match_plain_same_slot(&two_diff, 2, &ctx, Some(true), &mut target).map(|r| r.1), Some(0b10));
    }
}
