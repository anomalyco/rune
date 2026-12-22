//! In-place text patching for dirty plain leaves inside `DEFERRED_OFFSCREEN` rows during
//! opportunistic same-slot plain reuse.
//!
//! When an eager-culled offscreen row mutates only plain leaf text content (matching
//! [`super::super::text_prep::prepare_text`]'s deferred-shape preconditions), patching
//! [`types::NodeText`] in place keeps the row reused without rebuilding it or re-syncing Taffy.
//! Replaced `TextSpec` handles, epochs, and `LayoutEngine` leaf measure hashes are journaled in a
//! lazily allocated undo list so `discard_measured` / `recycle_pass` restore `TreeState` and
//! `LayoutEngine` byte-for-byte while accepted commits recycle replaced `Rc<TextSpec>`s back into
//! `rune_el::el::pool`.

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

/// Rollback entry for one in-place patched `DEFERRED_OFFSCREEN` text leaf.
pub(crate) struct DeferredTextUndo {
    #[cfg(not(target_arch = "wasm32"))]
    slot: types::NodeSlot,
    #[cfg(not(target_arch = "wasm32"))]
    row_slot: types::NodeSlot,
    #[cfg(not(target_arch = "wasm32"))]
    prev_spec: crate::cold::SharedBox<TextSpec>,
    #[cfg(not(target_arch = "wasm32"))]
    prev_text_epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    prev_node_epoch: u32,
    #[cfg(not(target_arch = "wasm32"))]
    prev_leaf_hash: u64,
}

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    static ALLOW_DEFER_TEXT_PATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PENDING_UNDO: std::cell::RefCell<Vec<DeferredTextUndo>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Panic-safe scope guard controlling whether [`super::try_reuse_plain_same_slot`] may patch dirty
/// plain text leaves inside `DEFERRED_OFFSCREEN` rows during a committing flatten pass.
///
/// Fails closed (`false`) outside a scoped [`Self::for_measurement`] pass (for instance during
/// isolated retained/remount flattens, drag-preview snapshots, `a11y_active`, `selection_active`,
/// content-sizing passes, `wasm32`, whenever a committed [`memo_reuse::FlattenedMemo`] overlaps (or
/// overlapped before `restore_memo` eviction) a deferred list, or while flattening inside a
/// `memo_record` subtree). Swaps the runtime's reusable `defer_patch_undo` buffer into thread-local storage
/// for the duration of `flatten_with_buf` so steady-state ticks avoid reallocating the journal and
/// interleaved `Runtime`s on the same thread remain isolated.
pub(crate) struct DeferTextPatchGuard {
    #[cfg(not(target_arch = "wasm32"))]
    prev: bool,
    #[cfg(not(target_arch = "wasm32"))]
    prev_undo: Vec<DeferredTextUndo>,
    #[cfg(not(target_arch = "wasm32"))]
    active: bool,
    #[cfg(not(target_arch = "wasm32"))]
    swapped_undo: bool,
}

impl DeferTextPatchGuard {
    /// Returns whether any committed memo span overlaps an active deferred eager-scroll cull list.
    ///
    /// Evaluate before `Measurement::restore_memo` so a cache miss that evicts a superseded
    /// `Built::id` from `memo_reuse.flattened` still gates deferred text patching off for that
    /// commit and any measurement retry.
    #[inline]
    pub(crate) fn has_memo_cull_overlap(
        m: &crate::runtime::commit::measurement::Measurement<'_>,
    ) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = m;
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            m.committing
                && m.prev_eager_culls.iter().any(|c| c.has_deferred)
                && memo_overlaps_deferred_cull(m)
        }
    }

    /// Temporarily clears `ALLOW_DEFER_TEXT_PATCH` while entering a `memo_record` subtree so
    /// brand-new or missed memos fail closed. Returns the prior flag for [`Self::resume`].
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn suspend() -> bool {
        ALLOW_DEFER_TEXT_PATCH.with(|c| c.replace(false))
    }

    /// Restores the flag returned by [`Self::suspend`] when leaving the outermost `memo_record`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn resume(prev: bool) {
        ALLOW_DEFER_TEXT_PATCH.with(|c| c.set(prev));
    }

    #[inline]
    pub(crate) fn for_measurement(
        m: &mut crate::runtime::commit::measurement::Measurement<'_>,
        had_memo_cull_overlap: bool,
    ) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (m, had_memo_cull_overlap);
            Self {}
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if commit_deferred_text_patches(&mut m.memo_reuse.defer_patch_undo) {
                m.memo_reuse.defer_patch_gen = m.memo_reuse.defer_patch_gen.wrapping_add(1);
            }
            let allow = can_defer_text_patch(m, had_memo_cull_overlap);
            let prev = ALLOW_DEFER_TEXT_PATCH.with(|c| c.replace(allow));
            let prev_undo = if allow {
                let scratch = std::mem::take(&mut m.memo_reuse.defer_patch_undo);
                PENDING_UNDO.with(|u| std::mem::replace(&mut *u.borrow_mut(), scratch))
            } else {
                Vec::new()
            };
            Self {
                prev,
                prev_undo,
                active: true,
                swapped_undo: allow,
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn finish(self, dst: &mut Vec<DeferredTextUndo>) {
        let _ = dst;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn finish(mut self, dst: &mut Vec<DeferredTextUndo>) {
        ALLOW_DEFER_TEXT_PATCH.with(|c| c.set(self.prev));
        if self.swapped_undo {
            let restore = std::mem::take(&mut self.prev_undo);
            *dst = PENDING_UNDO.with(|u| std::mem::replace(&mut *u.borrow_mut(), restore));
        }
        self.active = false;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DeferTextPatchGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let prev = self.prev;
        ALLOW_DEFER_TEXT_PATCH.try_with(|c| c.set(prev)).ok();
        if self.swapped_undo {
            let restore = std::mem::take(&mut self.prev_undo);
            let mut abandoned = PENDING_UNDO
                .try_with(|u| std::mem::replace(&mut *u.borrow_mut(), restore))
                .unwrap_or_default();
            let _ = commit_deferred_text_patches(&mut abandoned);
        }
    }
}

/// Drains `undo` on commit (or abandoned guard drop), recycling replaced `Rc<TextSpec>` handles
/// back into the element pool while retaining `undo`'s vector capacity for subsequent ticks.
#[inline]
pub(crate) fn commit_deferred_text_patches(undo: &mut Vec<DeferredTextUndo>) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        undo.clear();
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if undo.is_empty() {
            return false;
        }
        crate::el::pool::recycle_text_spec_batch(undo.drain(..).map(|u| u.prev_spec.into_rc()));
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn rollback_deferred_text_patches(
    undo: &mut Vec<DeferredTextUndo>,
    tree: &mut types::TreeState,
    taffy: &mut LayoutEngine,
) {
    let mut row_slots = rune_core::SmallVec::<types::NodeSlot, 16>::new();
    for u in undo.drain(..) {
        let taffy_slot = SlotId(u.slot as u32);
        let Some(n) = tree.get_node_mut(u.slot) else {
            crate::el::pool::recycle_text_spec_rc(u.prev_spec.into_rc());
            continue;
        };
        if let Some(tn) = n.cold.text_mut() {
            let discarded = std::mem::replace(&mut tn.spec, u.prev_spec);
            tn.layout = None;
            tn.epoch = u.prev_text_epoch;
            n.layout_flags.set_text_no_hard_break(false);
            crate::el::pool::recycle_text_spec_rc(discarded.into_rc());
        } else {
            crate::el::pool::recycle_text_spec_rc(u.prev_spec.into_rc());
        }
        let was_deferred = n.deferred_offscreen();
        n.epoch = u.prev_node_epoch;
        n.set_deferred_offscreen(true);
        n.set_elided(None);
        taffy.set_leaf_hash(taffy_slot, u.prev_leaf_hash);
        let woke = !was_deferred
            || taffy.has_cached_layout(taffy_slot)
            || tree
                .get_node(u.row_slot)
                .is_some_and(|r| taffy.has_cached_layout(r.taffy));
        if woke {
            if tree.is_present(u.row_slot) {
                row_slots.clear();
                for s in tree.walk_present_from(u.row_slot) {
                    row_slots.push(s);
                }
                for (j, &s) in row_slots.iter().enumerate() {
                    if let Some(node) = tree.get_node_mut(s) {
                        if taffy.has_cached_layout(node.taffy) {
                            taffy.clear_slot_cache(node.taffy);
                        }
                        if j > 0 {
                            node.set_deferred_offscreen(true);
                            node.set_text_layout(None);
                            node.set_elided(None);
                        }
                    }
                }
            } else if taffy.has_cached_layout(taffy_slot) {
                taffy.clear_slot_cache(taffy_slot);
            }
        }
    }
}

/// Rolls back any in-place deferred text patches from a discarded pass, restoring previous
/// `TextSpec`s, epochs, `DEFERRED_OFFSCREEN` flags, and `LayoutEngine` leaf measure hashes
/// byte-for-byte.
#[inline]
pub(crate) fn restore_deferred_text_undo(
    tree: &mut types::TreeState,
    undo_list: &mut Vec<DeferredTextUndo>,
    taffy: &mut LayoutEngine,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (tree, undo_list, taffy);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !undo_list.is_empty() {
        rollback_deferred_text_patches(undo_list, tree, taffy);
    }
}

/// Lazily borrows `PENDING_UNDO` out of TLS once per `PlainContainerFrame::next_child` run when
/// the first deferred text patch fires, amortizing TLS + `RefCell` overhead across tens of
/// thousands of offscreen rows while restoring on drop (including unwind).
#[derive(Default)]
pub(super) struct PendingUndoGuard {
    #[cfg(not(target_arch = "wasm32"))]
    buf: Option<Vec<DeferredTextUndo>>,
}

impl PendingUndoGuard {
    #[inline(always)]
    pub(super) const fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            buf: None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn get_mut(&mut self) -> &mut Vec<DeferredTextUndo> {
        self.buf.get_or_insert_with(|| PENDING_UNDO.with(|u| std::mem::take(&mut *u.borrow_mut())))
    }

    #[inline(always)]
    pub(super) fn restore(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(buf) = self.buf.take() {
            PENDING_UNDO.try_with(|u| *u.borrow_mut() = buf).ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PendingUndoGuard {
    #[inline(always)]
    fn drop(&mut self) {
        self.restore();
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
fn slot_overlaps_subtree(
    tree: &types::TreeState,
    root: types::NodeSlot,
    list_slot: types::NodeSlot,
) -> bool {
    tree.contains_descendant(list_slot, root) || tree.contains_descendant(root, list_slot)
}

#[cfg(not(target_arch = "wasm32"))]
fn memo_overlaps_deferred_cull(m: &crate::runtime::commit::measurement::Measurement<'_>) -> bool {
    let memo = &*m.memo_reuse;
    if memo.flattened.is_empty()
        && memo.flattened_lists.is_empty()
        && memo.flattened_siblings.is_empty()
    {
        return false;
    }
    let tree: &types::TreeState = &m.tree;
    for c in m.prev_eager_culls.iter().filter(|c| c.has_deferred) {
        let list_slot = c.list_idx();
        if !c.has_fresh_rows_tree(tree, list_slot) {
            return true;
        }
        if memo
            .flattened
            .values()
            .any(|f| f.node_count > 0 && slot_overlaps_subtree(tree, f.root_slot, list_slot))
            || memo
                .flattened_lists
                .values()
                .any(|f| f.node_count > 0 && slot_overlaps_subtree(tree, f.root_slot, list_slot))
            || memo.flattened_siblings.values().any(|f| {
                f.node_count > 0
                    && f.roots
                        .iter()
                        .any(|&r| slot_overlaps_subtree(tree, r, list_slot))
            })
        {
            return true;
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn can_defer_text_patch(
    m: &crate::runtime::commit::measurement::Measurement<'_>,
    had_memo_cull_overlap: bool,
) -> bool {
    if had_memo_cull_overlap
        || !m.committing
        || m.a11y_active
        || m.selection_active
        || m.content_sizing.fits_any()
        || m.eager_scroll_cull_disabled
        || !m.prev_eager_culls.iter().any(|c| c.has_deferred)
    {
        return false;
    }
    !memo_overlaps_deferred_cull(m)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn short_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len();
    if len != b.len() {
        return false;
    }
    if len > 16 {
        return a == b;
    }
    if len >= 8 {
        return match (
            a.first_chunk::<8>(),
            b.first_chunk::<8>(),
            a.last_chunk::<8>(),
            b.last_chunk::<8>(),
        ) {
            (Some(a0), Some(b0), Some(a1), Some(b1)) => {
                u64::from_ne_bytes(*a0) == u64::from_ne_bytes(*b0)
                    && u64::from_ne_bytes(*a1) == u64::from_ne_bytes(*b1)
            }
            _ => false,
        };
    }
    if len >= 4 {
        return match (
            a.first_chunk::<4>(),
            b.first_chunk::<4>(),
            a.last_chunk::<4>(),
            b.last_chunk::<4>(),
        ) {
            (Some(a0), Some(b0), Some(a1), Some(b1)) => {
                u32::from_ne_bytes(*a0) == u32::from_ne_bytes(*b0)
                    && u32::from_ne_bytes(*a1) == u32::from_ne_bytes(*b1)
            }
            _ => false,
        };
    }
    match len {
        0 => true,
        1 => a[0] == b[0],
        2 => a[0] == b[0] && a[1] == b[1],
        3 => a[0] == b[0] && a[1] == b[1] && a[2] == b[2],
        _ => false,
    }
}

#[inline(always)]
pub(super) fn opt_bytes_eq(a: Option<&[u8]>, b: Option<&[u8]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => short_bytes_eq(x, y),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContentCheck {
    Unchecked,
    KnownEqual,
    KnownDifferDefer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextMatch {
    Equal,
    DeferPatch,
    Mismatch,
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn plain_text_style_eq(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    old_no_hard_break: bool,
    same_content: bool,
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
        || flags.case().is_some()
        || old_t.flags.case().is_some()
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
    if expected_flags != old_t.flags
        || !super::color_bits_eq(old_t.color, expected_color)
        || !(TextSpec::style_ptr_eq(new_t, old_t) || old_t.style_ref.matches_ref(&new_t.style))
        || *max_lines != old_t.max_lines
        || reveal.to_bits() != old_t.reveal.to_bits()
        || *align != old_t.align
        || *wrap != old_t.wrap
        || *truncate != old_t.truncate
        || *truncate_fade != old_t.truncate_fade
        || *justify != old_t.justify
        || *exact_lines != old_t.exact_lines
        || *by_line != old_t.by_line
        || *reveal_unit != old_t.reveal_unit
    {
        return false;
    }
    // Both `cold` slots are empty, `case()` is `None`, and `wrap`/`truncate`/`truncate_fade`
    // match. When `!same_content`, the caller already rejected `truncate || truncate_fade`;
    // when `same_content`, scanning `new_t.content` once covers both specs via raw bytes
    // (skipping `InlineTextStr::as_str`'s UTF-8 re-validation).
    if same_content {
        if !new_t.collapses_hard_breaks() {
            return true;
        }
        if old_no_hard_break {
            debug_assert!(
                !rune_el::text::CaseSource::contains_hard_line_break_bytes(old_t.content.as_bytes()),
                "TEXT_NO_HARD_BREAK set on committed Node containing hard line break"
            );
            return true;
        }
        !rune_el::text::CaseSource::contains_hard_line_break_bytes(new_t.content.as_bytes())
    } else {
        debug_assert!(!new_t.collapses_hard_breaks() && !old_t.collapses_hard_breaks());
        true
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn match_plain_text(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    old_no_hard_break: bool,
    content: ContentCheck,
    scale_bits: u32,
    foreground: Option<Color>,
) -> TextMatch {
    if new_t.is_input_plain_content() || old_t.is_input_plain_content() {
        return TextMatch::Mismatch;
    }
    match_plain_text_checked(
        new_t, old_t, old_deferred, old_no_hard_break, content, scale_bits, foreground,
    )
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn match_plain_text_checked(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    old_no_hard_break: bool,
    content: ContentCheck,
    scale_bits: u32,
    foreground: Option<Color>,
) -> TextMatch {
    debug_assert!(!new_t.is_input_plain_content() && !old_t.is_input_plain_content());
    let same_content = match content {
        ContentCheck::Unchecked => new_t.content_eq(old_t),
        ContentCheck::KnownEqual => {
            debug_assert!(new_t.content_eq(old_t));
            true
        }
        ContentCheck::KnownDifferDefer => {
            debug_assert!(!new_t.content_eq(old_t));
            false
        }
    };
    if !same_content
        && (content != ContentCheck::KnownDifferDefer
            || !old_deferred
            || new_t.truncate
            || new_t.truncate_fade
            || new_t.elide() != crate::el::Elide::End)
    {
        return TextMatch::Mismatch;
    }
    if !plain_text_style_eq(
        new_t, old_t, old_deferred, old_no_hard_break, same_content, scale_bits, foreground,
    ) {
        return TextMatch::Mismatch;
    }
    if same_content { TextMatch::Equal } else { TextMatch::DeferPatch }
}

/// Fast pre-check for a dirty child text leaf inside a candidate 1-level row.
///
/// Requires an active [`DeferTextPatchGuard`] (`allow_defer`), no inherited language override,
/// `DEFERRED_OFFSCREEN` with a committed `NodeId`, no retained layout or handlers, and empty Taffy
/// caches on both the immediate parent and child.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn can_patch_child(
    child: &El,
    old_child: &Node,
    old_has_layout: bool,
    old_root_taffy: SlotId,
    lang_idx: u8,
    taffy: &LayoutEngine,
    allow_defer: bool,
) -> bool {
    allow_defer
        && lang_idx == types::NodeTables::NO_LANG
        && old_child.deferred_offscreen()
        && !old_has_layout
        && old_child.id != NodeId(0)
        && old_child.handlers.is_empty()
        && child.handlers.is_empty()
        && !taffy.has_cached_layout(old_child.taffy)
        && !taffy.has_cached_layout(old_root_taffy)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn deferred_row_slot(tree: &types::TreeState, slot: types::NodeSlot) -> types::NodeSlot {
    let mut cur = slot;
    while let Some(node) = tree.get_node(cur)
        && node.deferred_offscreen()
        && let Some(parent) = node.parent()
        && parent != cur
    {
        cur = parent;
    }
    cur
}

/// Replaces `n`'s [`TextSpec`] with `spec`, clears `taffy`'s cached leaf measure hash to `0`,
/// canonicalizes direction, inherited foreground color, and deferred shape metadata while dropping
/// any cached layout, preserving `NodeFlags::DEFERRED_OFFSCREEN`, and journaling the prior state
/// for rollback or post-commit pool recycling (leaving `delta.updated` clean so offscreen rows
/// stay skipped by `apply`/`keep_epoch`/`PaintKeep` until woken).
#[allow(clippy::too_many_arguments)]
#[inline]
fn apply_deferred_text_patch(
    n: &mut Node,
    taffy: &mut LayoutEngine,
    slot: types::NodeSlot,
    row_slot: types::NodeSlot,
    mut spec: crate::cold::SharedBox<TextSpec>,
    scale_bits: u32,
    foreground: Option<Color>,
    undo_guard: &mut PendingUndoGuard,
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
    let taffy_slot = SlotId(slot as u32);
    let prev_node_epoch = n.epoch;
    let prev_leaf_hash = taffy.clear_leaf_hash(taffy_slot);
    if let Some(tn) = n.cold.text_mut() {
        let prev_spec = std::mem::replace(&mut tn.spec, spec);
        tn.layout = None;
        n.layout_flags.set_text_no_hard_break(false);
        let prev_text_epoch = std::mem::replace(&mut tn.epoch, DEFERRED_PATCH_TEXT_EPOCH);
        #[cfg(not(target_arch = "wasm32"))]
        undo_guard.get_mut().push(DeferredTextUndo {
            slot,
            row_slot,
            prev_spec,
            prev_text_epoch,
            prev_node_epoch,
            prev_leaf_hash,
        });
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (row_slot, prev_text_epoch, prev_node_epoch, prev_leaf_hash, undo_guard);
            crate::el::pool::recycle_text_spec_rc(prev_spec.into_rc());
        }
    } else {
        let _ = (row_slot, prev_node_epoch, prev_leaf_hash, undo_guard);
        debug_assert!(
            false,
            "apply_deferred_text_patch requires existing NodeText"
        );
    }
    n.set_elided(None);
    debug_assert!(n.deferred_offscreen());
}

/// Applies every child bit set in `patch_mask` to `tree.node_mut(child_slots[k])` using `take_spec`
/// (which clones from `&El` or takes out of `&mut El`).
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn apply_patch_mask(
    tree: &mut types::TreeState,
    taffy: &mut LayoutEngine,
    root_slot: types::NodeSlot,
    root_deferred: bool,
    child_slots: &[types::NodeSlot],
    mut patch_mask: u8,
    scale_bits: u32,
    foreground: Option<Color>,
    undo_guard: &mut PendingUndoGuard,
    mut take_spec: impl FnMut(usize) -> Option<crate::cold::SharedBox<TextSpec>>,
) {
    #[cfg(not(target_arch = "wasm32"))]
    let row_slot = if root_deferred { deferred_row_slot(tree, root_slot) } else { root_slot };
    #[cfg(target_arch = "wasm32")]
    let row_slot = {
        let _ = root_deferred;
        root_slot
    };
    while patch_mask != 0 {
        let k = patch_mask.trailing_zeros() as usize;
        patch_mask &= patch_mask - 1;
        let slot = child_slots[k];
        if let Some(spec) = take_spec(k) {
            apply_deferred_text_patch(
                tree.node_mut(slot),
                taffy,
                slot,
                row_slot,
                spec,
                scale_bits,
                foreground,
                undo_guard,
            );
            super::record_defer_patch_hit();
        }
    }
}
