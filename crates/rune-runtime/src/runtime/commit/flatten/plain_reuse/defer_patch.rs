//! In-place text patching for dirty plain leaves inside `DEFERRED_OFFSCREEN` rows during
//! opportunistic same-slot plain reuse.
//!
//! When an eager-culled offscreen row mutates only plain leaf text content (matching
//! [`super::super::text_prep::prepare_text`]'s deferred-shape preconditions), patching the moved
//! [`types::NodeText`] keeps the row inside a `same_path`, `moved` [`memo_reuse::ReusedSpan`]
//! instead of rebuilding the row and re-syncing Taffy.

#![forbid(unsafe_code)]

use super::super::*;

/// Sentinel [`types::NodeText::epoch`] stamped on patched `DEFERRED_OFFSCREEN` leaves.
///
/// While the row stays deferred offscreen, `relayout` skips it and `Node::epoch` stays unchanged so
/// `PaintKeep`'s `finish_clean_span_fast` and `try_skip_deferred_cull_run` keep skipping it in
/// bulk. When the row later wakes up inside a commit, `lay_out_text` writes the current
/// `TextSystem::text_epoch()`, which differs from this sentinel and causes `relayout` to bump
/// `Node::epoch` and set `bumped_reused_epoch` so `PaintKeep` never replays empty offscreen
/// records. (Scroll-only `materialize_row_in_place` already bumps `Node::epoch` unconditionally.)
const DEFERRED_PATCH_TEXT_EPOCH: u64 = u64::MAX;

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static ALLOW_DEFER_TEXT_PATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Panic-safe scope guard controlling whether [`super::try_reuse_plain_same_slot`] may patch dirty
/// plain text leaves inside `DEFERRED_OFFSCREEN` rows during a committing flatten pass.
///
/// Fails closed (`false`) outside a scoped [`Self::for_measurement`] pass (for instance during
/// isolated retained/remount flattens, drag-preview snapshots, `a11y_active`, `selection_active`,
/// content-sizing passes, `wasm32`, or whenever a committed [`memo_reuse::FlattenedMemo`] overlaps a
/// deferred list and could be replayed after a `discard_measured` / `recycle_pass` rollback).
/// Using a scoped guard avoids adding fields to `MemoFlattenCtx` or `FlattenTarget`, which are
/// constructed by literal in downstream crates.
pub(crate) struct DeferTextPatchGuard {
    #[cfg(not(target_arch = "wasm32"))]
    prev: bool,
}

impl DeferTextPatchGuard {
    #[inline]
    pub(crate) fn for_measurement(
        m: &crate::runtime::commit::measurement::Measurement<'_>,
    ) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = m;
            Self {}
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let allow = can_defer_text_patch(m);
            let prev = ALLOW_DEFER_TEXT_PATCH.with(|c| c.replace(allow));
            Self { prev }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DeferTextPatchGuard {
    #[inline]
    fn drop(&mut self) {
        let prev = self.prev;
        ALLOW_DEFER_TEXT_PATCH.with(|c| c.set(prev));
    }
}

#[inline]
pub(super) fn is_allowed() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        ALLOW_DEFER_TEXT_PATCH.with(std::cell::Cell::get)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn flat_overlaps_cull(
    flat: &memo_reuse::FlattenedMemo,
    old_nodes: &[Node],
    list_idx: usize,
) -> bool {
    let flat_end = flat.start.saturating_add(flat.len);
    (flat.start <= list_idx && list_idx < flat_end)
        || old_nodes.get(flat.start).and_then(Node::parent) == Some(list_idx)
}

#[cfg(not(target_arch = "wasm32"))]
fn can_defer_text_patch(m: &crate::runtime::commit::measurement::Measurement<'_>) -> bool {
    if !m.committing
        || m.a11y_active
        || m.selection_active
        || m.content_sizing.fits_any()
        || m.eager_scroll_cull_disabled
        || !m.prev_eager_culls.iter().any(|c| c.has_deferred)
    {
        return false;
    }
    let memo = &*m.memo_reuse;
    if memo.flattened.is_empty()
        && memo.flattened_lists.is_empty()
        && memo.flattened_siblings.is_empty()
    {
        return true;
    }
    let old_nodes: &[Node] = m.nodes;
    let present_len = m.memo.present_len.min(old_nodes.len());
    for c in m.prev_eager_culls.iter().filter(|c| c.has_deferred) {
        let ls = c.list_idx();
        if !c.has_fresh_rows(old_nodes, present_len, ls) {
            return false;
        }
        if memo
            .flattened
            .values()
            .any(|f| flat_overlaps_cull(f, old_nodes, ls))
            || memo
                .flattened_lists
                .values()
                .any(|f| flat_overlaps_cull(f, old_nodes, ls))
            || memo
                .flattened_siblings
                .values()
                .any(|f| flat_overlaps_cull(f, old_nodes, ls))
        {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TextMatch {
    Equal,
    DeferPatch,
    Mismatch,
}

#[inline]
fn plain_text_style_eq(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    scale_bits: u32,
    foreground: Option<Color>,
) -> bool {
    let TextSpec {
        content: _,
        spans,
        style_ref: _,
        cold,
        shape_key: _,
        color,
        shape_scale: _,
        reveal,
        max_lines,
        flags,
        align,
        wrap,
        truncate,
        truncate_fade,
        justify,
        selectable,
        redacted,
        exact_lines,
        by_line,
        reveal_unit,
    } = new_t;
    if cold.get().is_some()
        || old_t.cold.get().is_some()
        || !spans.is_empty()
        || !old_t.spans.is_empty()
        || *redacted
        || old_t.redacted
        || *selectable
        || old_t.selectable
        || *reveal >= 0.0
        || old_t.reveal >= 0.0
        || new_t.has_display_projection()
        || old_t.has_display_projection()
        || new_t.is_input_plain_content()
        || old_t.is_input_plain_content()
        || old_t.shape_scale != scale_bits
    {
        return false;
    }
    let expected_dir =
        crate::el::step_text_dir(new_t.dir(), crate::el::TextDirEvent::Flatten(None));
    let mut expected_flags = *flags;
    // Offscreen deferred text leaves may omit `SHAPE_KEYED` while preserving
    // `shape_scale == scale_bits`; active/visible leaves always require `SHAPE_KEYED == true`.
    let expect_keyed = !old_deferred || old_t.flags.has(crate::el::TextFlags::SHAPE_KEYED);
    expected_flags.set(crate::el::TextFlags::SHAPE_KEYED, expect_keyed);
    expected_flags.set_dir(expected_dir);
    let expected_color = match foreground {
        Some(fg) if !new_t.inked() => fg,
        _ => *color,
    };
    expected_flags == old_t.flags
        && super::color_bits_eq(old_t.color, expected_color)
        && (TextSpec::style_ptr_eq(new_t, old_t) || old_t.style_ref.matches(new_t.style))
        && *max_lines == old_t.max_lines
        && reveal.to_bits() == old_t.reveal.to_bits()
        && *align == old_t.align
        && *wrap == old_t.wrap
        && *truncate == old_t.truncate
        && *truncate_fade == old_t.truncate_fade
        && *justify == old_t.justify
        && *exact_lines == old_t.exact_lines
        && *by_line == old_t.by_line
        && *reveal_unit == old_t.reveal_unit
}

#[inline]
pub(super) fn match_plain_text(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    allow_defer_patch: bool,
    scale_bits: u32,
    foreground: Option<Color>,
) -> TextMatch {
    let same_content = new_t.content_str() == old_t.content_str();
    if !same_content
        && (!allow_defer_patch
            || !old_deferred
            || new_t.truncate
            || new_t.truncate_fade
            || new_t.elide() != crate::el::Elide::End)
    {
        return TextMatch::Mismatch;
    }
    if !plain_text_style_eq(new_t, old_t, old_deferred, scale_bits, foreground) {
        return TextMatch::Mismatch;
    }
    if same_content {
        TextMatch::Equal
    } else {
        TextMatch::DeferPatch
    }
}

/// Fast pre-check for a dirty child text leaf inside a candidate 1-level row.
///
/// Requires the child to be `DEFERRED_OFFSCREEN` with a committed `NodeId`, no retained layout or
/// handlers, no inherited language override, empty Taffy caches on both the row root and the child
/// (avoiding stale measurements without calling `clear_slot_cache` / `overflow_uniform_grids` or
/// dirtying ancestor scrollport slots), and an active [`DeferTextPatchGuard`].
#[inline]
pub(super) fn can_patch_child(
    child: &El,
    old_child: &Node,
    old_root_taffy: SlotId,
    lang_idx: u8,
    taffy: &LayoutEngine,
    already_allowed: bool,
) -> bool {
    old_child.deferred_offscreen()
        && old_child.id != NodeId(0)
        && old_child.text_layout().is_none()
        && old_child.handlers.is_empty()
        && child.handlers.is_empty()
        && lang_idx == types::NodeTables::NO_LANG
        && !taffy.has_cached_layout(old_child.taffy)
        && !taffy.has_cached_layout(old_root_taffy)
        && (already_allowed || is_allowed())
}

/// Replaces `n`'s [`TextSpec`] with `spec`, canonicalizing direction, inherited foreground color,
/// and deferred shape metadata while dropping any cached layout and preserving
/// `NodeFlags::DEFERRED_OFFSCREEN`.
#[inline]
fn apply_deferred_text_patch(
    n: &mut Node,
    mut spec: crate::cold::SharedBox<TextSpec>,
    scale_bits: u32,
    foreground: Option<Color>,
) {
    let dir = crate::el::step_text_dir(spec.dir(), crate::el::TextDirEvent::Flatten(None));
    if spec.dir() != dir {
        spec.set_dir(dir);
    }
    if let Some(fg) = foreground
        && !spec.inked()
        && !super::color_bits_eq(spec.color, fg)
    {
        spec.color = fg;
    }
    spec.defer_shape_at_scale(scale_bits);
    if let Some(tn) = n.cold.text_mut() {
        tn.spec = spec;
        tn.layout = None;
        tn.epoch = DEFERRED_PATCH_TEXT_EPOCH;
    } else {
        debug_assert!(
            false,
            "apply_deferred_text_patch requires existing NodeText"
        );
    }
    n.set_elided(None);
    debug_assert!(n.deferred_offscreen());
}

/// Applies every child bit set in `patch_mask` to `nodes[new_start + 1 + k]` using `take_spec`
/// (which clones from `&El` or takes out of `&mut El`).
#[inline]
pub(super) fn apply_patch_mask(
    nodes: &mut [Node],
    new_start: usize,
    mut patch_mask: u8,
    scale_bits: u32,
    foreground: Option<Color>,
    mut take_spec: impl FnMut(usize) -> Option<crate::cold::SharedBox<TextSpec>>,
) {
    while patch_mask != 0 {
        let k = patch_mask.trailing_zeros() as usize;
        patch_mask &= patch_mask - 1;
        if let Some(spec) = take_spec(k) {
            apply_deferred_text_patch(&mut nodes[new_start + 1 + k], spec, scale_bits, foreground);
            super::record_defer_patch_hit();
        }
    }
}
