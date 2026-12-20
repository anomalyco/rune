//! In-place text patching for dirty plain leaves inside `DEFERRED_OFFSCREEN` rows during
//! opportunistic same-slot plain reuse.
//!
//! When an eager-culled offscreen row mutates only plain leaf text content (matching
//! [`super::super::text_prep::prepare_text`]'s deferred-shape preconditions), patching the moved
//! [`types::NodeText`] keeps the row inside a `same_path`, `moved` [`memo_reuse::ReusedSpan`]
//! instead of rebuilding the row and re-syncing Taffy. Replaced `TextSpec` handles, epochs, and
//! `LayoutEngine` leaf measure hashes are journaled in a lazily allocated undo list so
//! `discard_measured` / `recycle_pass` restore `old_nodes` and `LayoutEngine` byte-for-byte while
//! accepted commits recycle replaced `Rc<TextSpec>`s back into `rune_el::el::pool`.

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
    old_idx: usize,
    #[cfg(not(target_arch = "wasm32"))]
    row_start: usize,
    #[cfg(not(target_arch = "wasm32"))]
    slot: SlotId,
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
    old_nodes: &mut [Node],
    taffy: &mut LayoutEngine,
) {
    for u in undo.drain(..) {
        let Some(n) = old_nodes.get_mut(u.old_idx) else {
            crate::el::pool::recycle_text_spec_rc(u.prev_spec.into_rc());
            continue;
        };
        if let Some(tn) = n.cold.text_mut() {
            let discarded = std::mem::replace(&mut tn.spec, u.prev_spec);
            tn.layout = None;
            tn.epoch = u.prev_text_epoch;
            crate::el::pool::recycle_text_spec_rc(discarded.into_rc());
        } else {
            crate::el::pool::recycle_text_spec_rc(u.prev_spec.into_rc());
        }
        let was_deferred = n.deferred_offscreen();
        n.epoch = u.prev_node_epoch;
        n.set_deferred_offscreen(true);
        n.set_elided(None);
        taffy.set_leaf_hash(u.slot, u.prev_leaf_hash);
        let woke = !was_deferred
            || taffy.has_cached_layout(u.slot)
            || old_nodes
                .get(u.row_start)
                .is_some_and(|r| taffy.has_cached_layout(r.taffy));
        if woke {
            if u.row_start < old_nodes.len() {
                let end =
                    crate::runtime::commit::eager_scroll_cull::subtree_end(old_nodes, u.row_start);
                for (j, node) in old_nodes[u.row_start..end].iter_mut().enumerate() {
                    if taffy.has_cached_layout(node.taffy) {
                        taffy.clear_slot_cache(node.taffy);
                    }
                    if j > 0 && !node.is_moved_stub() {
                        node.set_deferred_offscreen(true);
                        node.set_text_layout(None);
                        node.set_elided(None);
                    }
                }
            } else if taffy.has_cached_layout(u.slot) {
                taffy.clear_slot_cache(u.slot);
            }
        }
    }
}

/// Restores moved nodes from a discarded pass and rolls back any in-place deferred text patches,
/// restoring previous `TextSpec`s, epochs, `DEFERRED_OFFSCREEN` flags, and `LayoutEngine` leaf
/// measure hashes byte-for-byte.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_moved_and_undo(
    old_nodes: &mut [Node],
    nodes: &mut [Node],
    prev_overrides: &HashMap<NodeId, MRect>,
    new_overrides: &HashMap<NodeId, MRect>,
    exiting_boxes: &HashMap<NodeId, rune_layout::BoxLayout>,
    hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
    reused: &[memo_reuse::ReusedSpan],
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    undo: &mut Vec<DeferredTextUndo>,
    taffy: &mut LayoutEngine,
) {
    let old_geom = types::NodeGeom::prev(taffy, prev_overrides, exiting_boxes, hidden_boxes, &[]);
    let new_geom = types::NodeGeom::with_overrides(taffy, new_overrides);
    memo_reuse::restore_moved_nodes(old_nodes, nodes, old_geom, new_geom, reused, departing_glides);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (undo, taffy);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !undo.is_empty() {
        rollback_deferred_text_patches(undo, old_nodes, taffy);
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
fn flat_overlaps_cull(flat: &memo_reuse::FlattenedMemo, list_idx: usize, list_end: usize) -> bool {
    flat.len > 0 && flat.start < list_end && flat.start.saturating_add(flat.len) > list_idx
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
    let old_nodes: &[Node] = m.nodes;
    let present_len = m.memo.present_len.min(old_nodes.len());
    for c in m.prev_eager_culls.iter().filter(|c| c.has_deferred) {
        let (ls, le) = (c.list_idx(), c.list_end());
        if !c.has_fresh_rows(old_nodes, present_len, ls) {
            return true;
        }
        if memo
            .flattened
            .values()
            .any(|f| flat_overlaps_cull(f, ls, le))
            || memo
                .flattened_lists
                .values()
                .any(|f| flat_overlaps_cull(f, ls, le))
            || memo
                .flattened_siblings
                .values()
                .any(|f| flat_overlaps_cull(f, ls, le))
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

/// Inline fast path matching `crate::el::step_text_dir(dir, TextDirEvent::Flatten(None))`,
/// avoiding a cross-crate call into `rune-el` on every plain text match and deferred patch while
/// keeping this change strictly inside `crates/rune-runtime`.
#[inline(always)]
pub(super) const fn flatten_none_text_dir(dir: crate::el::TextDir) -> crate::el::TextDir {
    match dir {
        crate::el::TextDir::ByteOrder => crate::el::TextDir::ByteOrder,
        crate::el::TextDir::Plaintext(_) => crate::el::TextDir::Plaintext(None),
        crate::el::TextDir::Auto | crate::el::TextDir::Fixed(_) => crate::el::TextDir::Auto,
    }
}

#[cold]
#[inline(never)]
fn style_matches_ref_slow(old_t: &TextSpec, new_t: &TextSpec) -> bool {
    old_t.style_ref.matches_ref(&new_t.style)
}

#[cold]
#[inline(never)]
fn reveal_negative_bits_eq_slow(new_reveal: f32, old_reveal: f32) -> bool {
    if new_reveal >= 0.0 || old_reveal >= 0.0 {
        return false;
    }
    new_reveal.to_bits() == old_reveal.to_bits()
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn plain_text_style_eq(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    scale_bits: u32,
    foreground: Option<Color>,
) -> bool {
    const NO_REVEAL_BITS: u32 = (-1.0f32).to_bits();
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
    // Both `cold` slots are already verified empty here, so checking `TextFlags::case` directly
    // skips the duplicate `cold.get()` reads inside `TextSpec::has_display_projection`.
    if cold.get().is_some()
        || old_t.cold.get().is_some()
        || !spans.is_empty()
        || !old_t.spans.is_empty()
        || flags.case().is_some()
        || old_t.flags.case().is_some()
        || flags.has(crate::el::TextFlags::INPUT_PLAIN_CONTENT)
        || old_t.flags.has(crate::el::TextFlags::INPUT_PLAIN_CONTENT)
        || old_t.shape_scale != scale_bits
    {
        return false;
    }
    let tail_diff = (*max_lines ^ old_t.max_lines)
        | u32::from(
            u8::from(*redacted)
                | u8::from(old_t.redacted)
                | u8::from(*selectable)
                | u8::from(old_t.selectable)
                | (*align as u8 ^ old_t.align as u8)
                | (u8::from(*wrap) ^ u8::from(old_t.wrap))
                | (u8::from(*truncate) ^ u8::from(old_t.truncate))
                | (u8::from(*truncate_fade) ^ u8::from(old_t.truncate_fade))
                | (u8::from(*justify) ^ u8::from(old_t.justify))
                | (u8::from(*exact_lines) ^ u8::from(old_t.exact_lines))
                | (u8::from(*by_line) ^ u8::from(old_t.by_line))
                | (*reveal_unit as u8 ^ old_t.reveal_unit as u8),
        );
    if tail_diff != 0 {
        return false;
    }
    let reveal_diff =
        (reveal.to_bits() ^ NO_REVEAL_BITS) | (old_t.reveal.to_bits() ^ NO_REVEAL_BITS);
    if reveal_diff != 0 && !reveal_negative_bits_eq_slow(*reveal, old_t.reveal) {
        return false;
    }
    let mut expected_flags = *flags;
    // Offscreen deferred text leaves may omit `SHAPE_KEYED` while preserving
    // `shape_scale == scale_bits`; active/visible leaves always require `SHAPE_KEYED == true`.
    let expect_keyed = !old_deferred || old_t.flags.has(crate::el::TextFlags::SHAPE_KEYED);
    expected_flags.set(crate::el::TextFlags::SHAPE_KEYED, expect_keyed);
    expected_flags.set_dir(flatten_none_text_dir(flags.dir()));
    let expected_color = match foreground {
        Some(fg) if !flags.has(crate::el::TextFlags::INKED) => fg,
        _ => *color,
    };
    expected_flags == old_t.flags
        && super::color_bits_eq(old_t.color, expected_color)
        && (TextSpec::style_ptr_eq(new_t, old_t) || style_matches_ref_slow(old_t, new_t))
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn match_plain_text(
    new_t: &TextSpec,
    old_t: &TextSpec,
    old_deferred: bool,
    content: ContentCheck,
    scale_bits: u32,
    foreground: Option<Color>,
) -> TextMatch {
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
/// handlers, no inherited language override, empty Taffy caches on both the immediate parent and
/// child (avoiding stale measurements without calling `clear_slot_cache` / `overflow_uniform_grids`
/// or dirtying ancestor scrollport slots), and an active [`DeferTextPatchGuard`].
#[inline]
pub(super) fn can_patch_child(
    child: &El,
    old_child: &Node,
    old_root_taffy: SlotId,
    lang_idx: u8,
    taffy: &LayoutEngine,
    allow_defer_patch: &mut Option<bool>,
) -> bool {
    if matches!(*allow_defer_patch, Some(false)) {
        return false;
    }
    old_child.deferred_offscreen()
        && old_child.id != NodeId(0)
        && old_child.text_layout().is_none()
        && old_child.handlers.is_empty()
        && child.handlers.is_empty()
        && lang_idx == types::NodeTables::NO_LANG
        && !taffy.has_cached_layout(old_child.taffy)
        && !taffy.has_cached_layout(old_root_taffy)
        && *allow_defer_patch.get_or_insert_with(is_allowed)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn deferred_row_start(old_nodes: &[Node], old_start: usize) -> usize {
    let mut cur = old_start;
    while let Some(node) = old_nodes.get(cur)
        && node.deferred_offscreen()
        && let Some(parent) = node.parent()
        && parent < cur
    {
        cur = parent;
    }
    cur
}

/// Replaces `n`'s [`TextSpec`] with `spec`, clears `taffy`'s cached leaf measure hash to `0`,
/// canonicalizes direction, inherited foreground color, and deferred shape metadata while dropping
/// any cached layout, preserving `NodeFlags::DEFERRED_OFFSCREEN`, and journaling the prior state
/// for rollback or post-commit pool recycling.
#[inline]
fn apply_deferred_text_patch(
    n: &mut Node,
    taffy: &mut LayoutEngine,
    old_idx: usize,
    row_start: usize,
    mut spec: crate::cold::SharedBox<TextSpec>,
    scale_bits: u32,
    foreground: Option<Color>,
) {
    let dir = flatten_none_text_dir(spec.dir());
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
    let slot = n.taffy;
    let prev_node_epoch = n.epoch;
    let prev_leaf_hash = taffy.clear_leaf_hash(slot);
    if let Some(tn) = n.cold.text_mut() {
        let prev_spec = std::mem::replace(&mut tn.spec, spec);
        tn.layout = None;
        let prev_text_epoch = std::mem::replace(&mut tn.epoch, DEFERRED_PATCH_TEXT_EPOCH);
        #[cfg(not(target_arch = "wasm32"))]
        PENDING_UNDO.with(|u| {
            u.borrow_mut().push(DeferredTextUndo {
                old_idx,
                row_start,
                slot,
                prev_spec,
                prev_text_epoch,
                prev_node_epoch,
                prev_leaf_hash,
            });
        });
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (
                old_idx,
                row_start,
                prev_text_epoch,
                prev_node_epoch,
                prev_leaf_hash,
            );
            crate::el::pool::recycle_text_spec_rc(prev_spec.into_rc());
        }
    } else {
        let _ = (old_idx, row_start, prev_node_epoch, prev_leaf_hash);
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
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn apply_patch_mask(
    nodes: &mut [Node],
    old_nodes: &[Node],
    taffy: &mut LayoutEngine,
    old_start: usize,
    new_start: usize,
    mut patch_mask: u8,
    scale_bits: u32,
    foreground: Option<Color>,
    mut take_spec: impl FnMut(usize) -> Option<crate::cold::SharedBox<TextSpec>>,
) {
    #[cfg(not(target_arch = "wasm32"))]
    let row_start = deferred_row_start(old_nodes, old_start);
    #[cfg(target_arch = "wasm32")]
    let row_start = {
        let _ = old_nodes;
        old_start
    };
    while patch_mask != 0 {
        let k = patch_mask.trailing_zeros() as usize;
        patch_mask &= patch_mask - 1;
        if let Some(spec) = take_spec(k) {
            apply_deferred_text_patch(
                &mut nodes[new_start + 1 + k],
                taffy,
                old_start + 1 + k,
                row_start,
                spec,
                scale_bits,
                foreground,
            );
            super::record_defer_patch_hit();
        }
    }
}
