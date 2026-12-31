//! Reusing a [`memo`](crate::memo)'s flattened `Node` subtree and Taffy `SlotId` subtree in place
//! across commits when neither the memo's inputs, its root modifiers, its path, nor its inherited
//! flatten state changed.
use super::*;

#[doc(hidden)] pub mod a11y_delta;
#[doc(hidden)] pub mod cache;
#[doc(hidden)] pub mod cache_commit;
#[doc(hidden)] pub mod parked;
#[doc(hidden)] pub mod same;
#[doc(hidden)] pub mod siblings;
#[doc(hidden)] pub use a11y_delta::{A11yDeltaEntry, A11yDeltaTracker};
#[doc(hidden)] pub use cache::{CleanScrollport, MemoReuseCache};
#[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(unused_imports))]
#[doc(hidden)] pub use parked::{ParkedFlatSubtree, ParkedKey, ParkedSubtrees, ParkedVirtualMeta};
#[doc(hidden)] pub use parked::stage_unmounted_for_park;
#[doc(hidden)] pub use same::same_root_el;
#[doc(hidden)] pub use same::same_visual;
#[doc(hidden)] pub use siblings::{FlatTarget, FlattenedSiblingSpan, SiblingSpanKey};
#[doc(hidden)] pub use siblings::{SiblingReuse, attach_retained_sibling_plan, take_retained_sibling_candidate, try_reuse_sibling_range};

/// Expected root style fields produced by `apply_scroll_x_child` (or untouched authored style when
/// `parent_sx.is_none()`), checked on live memo reuse and parked splices so direct children of
/// horizontal scroll viewports (`parent_sx.is_some()`) reuse/park soundly without altering
/// `InheritedFlatten`.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct ScrollXRootExpect {
    #[doc(hidden)] pub width: Dimension,
    flex_basis: Dimension,
    min_width: LengthPercentageAuto,
    flex_shrink_bits: u32,
    align_self: Option<AlignSelf>,
}

impl ScrollXRootExpect {
    #[inline]
    #[doc(hidden)] pub fn from_style(style: &CompactStyle) -> Self {
        Self {
            width: style.size().width,
            flex_basis: style.flex_basis(),
            min_width: style.min_size().width,
            flex_shrink_bits: style.flex_shrink().to_bits(),
            align_self: style.align_self(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches(self, style: &CompactStyle) -> bool {
        style.size().width == self.width
            && style.flex_basis() == self.flex_basis
            && style.min_size().width == self.min_width
            && style.flex_shrink().to_bits() == self.flex_shrink_bits
            && style.align_self() == self.align_self
    }
}

#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct InheritedFlatten {
    #[doc(hidden)] pub motion: Spring,
    #[doc(hidden)] pub in_row: RowLayout,
    #[doc(hidden)] pub parent_is_stack: bool,
    #[doc(hidden)] pub instant_changes: bool,
    #[doc(hidden)] pub instant_entrances: bool,
    #[doc(hidden)] pub hidden: bool,
    #[doc(hidden)] pub inert: bool,
    /// The parent's `El::selection_enabled(false)` subtree.
    #[doc(hidden)] pub selection_off: bool,
    #[doc(hidden)] pub freeze_while_selected: bool,
    #[doc(hidden)] pub in_secure: bool,
    /// The parent's flow (`El::dir`).
    #[doc(hidden)] pub flow: crate::el::Flow,
    #[doc(hidden)] pub directed: bool,
    #[doc(hidden)] pub lang: Option<crate::text::Language>,
    #[doc(hidden)] pub font_synthesis: crate::text::FontSynthesis,
    #[doc(hidden)] pub calibrate_baseline: bool,
    #[doc(hidden)] pub in_whole_rows: bool,
    #[doc(hidden)] pub trace_namespace: Option<(&'static str, &'static str)>,
    #[doc(hidden)] pub text_wrap: Option<crate::text::TextWrap>,
    #[doc(hidden)] pub scale_bits: u32,
    /// The window's foreground (`Cx::foreground`), which a memo's uncoloured text took.
    #[doc(hidden)] pub foreground: Option<Color>,
}

#[doc(hidden)] pub struct FlattenedMemo {
    #[doc(hidden)] pub root_slot: types::NodeSlot,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub root_id: NodeId,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
    /// Cached subtree capability flags (`HAS_INPUT | HAS_OVERFLOW | HAS_PIXEL_ASPECT | HAS_SECURE | HAS_VIRTUAL`)
    /// computed once when committed so `reuse_flattened_subtree` avoids separate pre-scans.
    #[doc(hidden)] pub flags: u8,
}

impl FlattenedMemo {
    #[doc(hidden)] pub const HAS_INPUT: u8 = 1 << 0;
    #[doc(hidden)] pub const HAS_OVERFLOW: u8 = 1 << 1;
    #[doc(hidden)] pub const HAS_PIXEL_ASPECT: u8 = 1 << 2;
    #[doc(hidden)] pub const HAS_SECURE: u8 = 1 << 3;
    #[doc(hidden)] pub const HAS_VIRTUAL: u8 = 1 << 4;

    #[inline]
    #[doc(hidden)] pub fn node_flags(n: &Node) -> u8 {
        let mut flags = 0u8;
        if n.input.is_some() {
            flags |= Self::HAS_INPUT;
        }
        if n.has_table_overflow() {
            flags |= Self::HAS_OVERFLOW;
        }
        if n.cold.get().and_then(|c| c.pixel_aspect).is_some() {
            flags |= Self::HAS_PIXEL_ASPECT;
        }
        if n.is_secure() {
            flags |= Self::HAS_SECURE;
        }
        if n.virtual_list() {
            flags |= Self::HAS_VIRTUAL;
        }
        flags
    }

    #[inline]
    #[doc(hidden)] pub fn subtree_flags(tree: &types::TreeState, root: types::NodeSlot) -> u8 {
        let mut flags = 0u8;
        for s in tree.walk_present_from(root) {
            flags |= Self::node_flags(tree.node(s));
        }
        flags
    }

    #[inline]
    #[doc(hidden)] pub fn roots_flags(tree: &types::TreeState, roots: &[types::NodeSlot]) -> u8 {
        let mut flags = 0u8;
        for &root in roots {
            flags |= Self::subtree_flags(tree, root);
        }
        flags
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_input(&self) -> bool {
        (self.flags & Self::HAS_INPUT) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_overflow(&self) -> bool {
        (self.flags & Self::HAS_OVERFLOW) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_pixel_aspect(&self) -> bool {
        (self.flags & Self::HAS_PIXEL_ASPECT) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_secure(&self) -> bool {
        (self.flags & Self::HAS_SECURE) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_virtual(&self) -> bool {
        (self.flags & Self::HAS_VIRTUAL) != 0
    }
}

#[doc(hidden)] pub struct PendingFlat {
    #[doc(hidden)] pub target: FlatTarget,
    #[doc(hidden)] pub root_slot: types::NodeSlot,
    #[doc(hidden)] pub sibling_roots: rune_core::SmallVec<types::NodeSlot, 4>,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
}

#[doc(hidden)] pub struct MemoFlattenCtx<'a> {
    #[doc(hidden)] pub committing: bool,
    #[doc(hidden)] pub committed: &'a HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub committed_lists: &'a HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub committed_siblings: Option<&'a HashMap<SiblingSpanKey, FlattenedSiblingSpan>>,
    #[doc(hidden)] pub parked: Option<(&'a ParkedSubtrees, u64)>,
    #[doc(hidden)] pub retained: Option<&'a crate::memo::retained::RetainedRegistry>,
    #[doc(hidden)] pub pending: Vec<PendingFlat>,
    /// What text, icons and text fields without their own colour draw in (`Cx::foreground`).
    #[doc(hidden)] pub foreground: Option<Color>,
    /// Runtime live clock and frame time for sampling `&Tween<f32>` live size bindings during flatten.
    #[doc(hidden)] pub live_clock: Option<(&'a Arc<()>, f64)>,
    /// True when the commit lands running motion (`tx.commit.lands()`), so smoothed live sizes snap to target.
    #[doc(hidden)] pub lands: bool,
    /// Set when flattening falls through on an unexpanded `HAS_VIRTUAL` memo placeholder whose
    /// virtual lists `keeps_windows` skipped populating.
    #[doc(hidden)] pub missed_virtual_memo: bool,
    #[doc(hidden)] pub frozen_texts: Option<&'a crate::runtime::selectable::freeze::FrozenMap>,
    #[doc(hidden)] pub frozen_applied: usize,
    #[doc(hidden)] pub reused_count: usize,
    #[doc(hidden)] pub scope_parent: Option<types::NodeSlot>,
}

#[doc(hidden)] pub fn inherited_for(
    parent: Option<usize>,
    nodes: &[Node],
    tables: &types::NodeTables,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    foreground: Option<Color>,
) -> (InheritedFlatten, Option<(Anim, Anim)>) {
    let parent_is_stack = parent.is_some_and(|p| nodes[p].growth.is_some());
    let instant_changes = parent.is_some_and(|p| nodes[p].instant_changes());
    let instant_entrances = parent.is_some_and(|p| nodes[p].instant_entrances());
    let hidden = parent.is_some_and(|p| nodes[p].hidden());
    let inert = parent.is_some_and(|p| nodes[p].inert());
    let trace_namespace = parent.and_then(|p| nodes[p].trace_namespace);
    let hover_within = parent.and_then(|p| tables.node_hover_within(&nodes[p]));
    (
        InheritedFlatten {
            motion,
            in_row,
            parent_is_stack,
            instant_changes,
            instant_entrances,
            hidden,
            inert,
            selection_off: parent.is_some_and(|p| nodes[p].selection_off()),
            freeze_while_selected: !parent.is_some_and(|p| nodes[p].in_secure())
                && parent.is_some_and(|p| nodes[p].freeze_while_selected()),
            in_secure: parent.is_some_and(|p| nodes[p].in_secure()),
            flow: parent.map_or(crate::el::Flow::Ltr, |p| nodes[p].flow()),
            directed: parent.is_some_and(|p| nodes[p].directed()),
            lang: parent.and_then(|p| tables.node_lang(&nodes[p])),
            font_synthesis: parent.map_or(crate::text::FontSynthesis::ALL, |p| nodes[p].font_synthesis()),
            calibrate_baseline: parent.is_some_and(|p| nodes[p].calibrate_baseline()),
            in_whole_rows: parent.is_some_and(|p| nodes[p].in_whole_rows()),
            trace_namespace,
            text_wrap: parent.and_then(|p| nodes[p].text_wrap),
            scale_bits: scale.to_bits(),
            foreground,
        },
        hover_within,
    )
}

#[doc(hidden)] pub fn path_matches(old_path: &str, parent_path: &str, key: Option<&str>, index: usize) -> bool {
    let tail = if parent_path.is_empty() {
        old_path
    } else {
        let Some(rest) = old_path.strip_prefix(parent_path).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        rest
    };
    match key {
        Some(k) => !tail.contains('/') && super::path::segment_matches_key(tail, k),
        None => tail.strip_prefix('#').is_some_and(|n| !n.contains('/') && n.parse::<usize>().ok() == Some(index)),
    }
}

#[inline]
#[doc(hidden)] pub fn node_reusable(n: &Node) -> bool {
    !n.is_secure()
        && !n.virtual_items()
        && n.handlers.get().is_none_or(|h| h.modal.is_none())
        && n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
            r.aspect_fit.is_none()
                && r.above.is_none()
                && r.portal.is_none()
                && !r.contents
                && (r.growth.is_none() || n.virtual_list())
        })
}

/// Whether freshly flattened virtual-row nodes can be reused across commits without breaking
/// secure-text, modal, anchor, aspect-fit, or non-virtual growth invariants.
#[doc(hidden)] pub fn nodes_reusable(slice: &[Node]) -> bool {
    slice.iter().all(node_reusable)
}

/// Whether every present node in `root`'s subtree satisfies [`node_reusable`].
#[doc(hidden)] pub fn subtree_reusable(tree: &types::TreeState, root: types::NodeSlot) -> bool {
    tree.is_present(root) && tree.walk_present_from(root).all(|s| node_reusable(tree.node(s)))
}

/// Whether every present node under each root in `roots` satisfies [`node_reusable`].
#[doc(hidden)] pub fn roots_reusable(tree: &types::TreeState, roots: &[types::NodeSlot]) -> bool {
    !roots.is_empty() && roots.iter().all(|&r| subtree_reusable(tree, r))
}

#[inline]
fn reset_reused_input_node(n: &mut Node, want_vm: bool) {
    let keep_live = n.text().is_some_and(|t| t.cold.live.is_some());
    let keep_paragraphs = matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)));
    if !keep_live {
        if !keep_paragraphs {
            n.set_text_layout(None);
        }
        n.set_elided(None);
        n.clear_tabular_layout();
    }
    n.epoch = crate::runtime::paint::state::next_epoch();
    n.clear_commit_marks();
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(want_vm);
    n.geom_flags = types::NodeGeomFlags::ZERO;
    n.clear_run_layout();
}

#[allow(clippy::too_many_arguments)]
fn reuse_flattened_subtree(
    flat: &FlattenedMemo,
    el: &El,
    parent: Option<types::NodeSlot>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    if !ctx.committing || flat.node_count == 0 {
        return None;
    }
    let root = flat.root_slot;
    if ctx.scope_parent == Some(root) || !tree.is_present(root) {
        return None;
    }
    let root_slot = SlotId(root as u32);
    let root_node = tree.node(root);
    if root_node.path.is_empty()
        || root_node.id != flat.root_id
        || root_node.taffy != root_slot
        || !taffy.can_reuse(flat.root_id.0, root_slot)
        || taffy.is_used_this_commit(flat.root_id.0)
    {
        return None;
    }
    // By value: a view that sets `hover_motion_within` above the memo builds a new pair each time.
    if flat.inherited != inherited || flat.hover_within != hover_within {
        return None;
    }
    if el.key.as_deref() != root_node.key.as_deref() {
        return None;
    }
    // Parent-path moves fall back to flattening cleanly instead of re-keying live slots in place.
    if !path_matches(root_node.path.as_str(), parent_path, el.key.as_deref(), index) {
        return None;
    }
    let has_input = flat.has_input();
    if has_input && flat.has_secure() {
        return None;
    }
    if let Some(exp) = sx_expect
        && !exp.matches(taffy.style(root_slot))
    {
        return None;
    }

    let check_pixel_aspect = flat.has_pixel_aspect();
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let mut visited = 0usize;
    let mut to_mutate: rune_core::SmallVec<(types::NodeSlot, bool), 4> = rune_core::SmallVec::new();
    #[cfg(debug_assertions)]
    let (mut dbg_input, mut dbg_pixel_aspect) = (false, false);

    for s in tree.walk_present_from(root) {
        visited += 1;
        if visited > flat.node_count || !tree.is_present(s) {
            return None;
        }
        let old = tree.node(s);
        let sid = SlotId(s as u32);
        if old.path.is_empty()
            || old.taffy != sid
            || taffy.is_slot_exiting(sid)
            || !taffy.can_reuse(old.id.0, sid)
        {
            return None;
        }
        // `sync_focus` (`input/focus/set.rs`) can promote an already-mounted input to secure in
        // place without updating `FlattenedMemo::flags`; re-check inline whenever the subtree
        // holds any input so dynamically promoted secure inputs never pass reuse.
        if has_input && old.is_secure() {
            return None;
        }
        // A picture that takes a side from its image's ratio keeps its layout only while the image
        // keeps that ratio: one still loading when it was flattened gets its size later.
        if check_pixel_aspect
            && !old
                .cold
                .get()
                .and_then(|c| c.pixel_aspect)
                .is_none_or(|r| old.vis.pixels.as_ref().is_some_and(|p| super::flatten::pixel_ratio(p) == r))
        {
            return None;
        }
        let want_vm = s == root && root_vm;
        let is_input = has_input && old.input.is_some();
        let state_changed = is_input || old.virtual_mount() != want_vm;
        if state_changed || old.rebuilt() || old.repainted() {
            to_mutate.push((s, state_changed));
        }
        #[cfg(debug_assertions)]
        {
            dbg_input |= old.input.is_some();
            dbg_pixel_aspect |= old.cold.get().and_then(|c| c.pixel_aspect).is_some();
        }
    }
    if visited != flat.node_count {
        return None;
    }
    #[cfg(debug_assertions)]
    {
        debug_assert_eq!(has_input, dbg_input, "FlattenedMemo::HAS_INPUT out of sync");
        debug_assert_eq!(check_pixel_aspect, dbg_pixel_aspect, "FlattenedMemo::HAS_PIXEL_ASPECT out of sync");
    }

    for s in tree.walk_present_from(root) {
        taffy.reuse_slot(SlotId(s as u32), s as u32);
    }
    for (s, push_delta) in to_mutate.iter().copied() {
        let is_input = has_input && tree.node(s).input.is_some();
        let want_vm = s == root && root_vm;
        if is_input {
            let taken_para = if !tree.node(s).is_secure()
                && matches!(tree.node(s).text_layout(), Some(crate::text::TextLayout::Paragraphs(_)))
            {
                tree.node_mut(s).take_text_layout()
            } else {
                None
            };
            tree.record_node_mutation(s, undo, push_delta.then_some(&mut *delta));
            let n = tree.node_mut(s);
            if let Some(pl) = taken_para {
                n.set_text_layout(Some(pl));
            }
            reset_reused_input_node(n, want_vm);
        } else {
            tree.record_commit_flags(s, undo, push_delta.then_some(&mut *delta));
            let n = tree.node_mut(s);
            if push_delta {
                n.set_virtual_mount(want_vm);
            }
            n.clear_commit_marks();
        }
    }
    if parent.is_none() && tree.node(root).parent().is_some() {
        tree.detach_slot(root, undo, delta);
        tree.record_node_mutation(root, undo, Some(delta));
        tree.node_mut(root).set_parent(None);
    }
    ctx.reused_count += flat.node_count;
    Some(root_slot)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_reuse_memo(
    el: &El,
    parent: Option<types::NodeSlot>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<(SlotId, bool)> {
    let built = el.memo_built()?;
    if !built.reusable || !same_root_el(el, built, false) {
        return None;
    }
    let (inherited, hover_within) = inherited_for(
        parent,
        tree.slots_slice(),
        &tree.tables,
        motion,
        in_row,
        scale,
        ctx.foreground,
    );
    if let Some(flat) = ctx.committed.get(&built.id) {
        return reuse_flattened_subtree(
            flat,
            el,
            parent,
            parent_path,
            index,
            inherited,
            hover_within,
            sx_expect,
            taffy,
            tree,
            delta,
            undo,
            ctx,
        )
        .map(|slot| (slot, false));
    }
    parked::try_splice_parked_memo(
        built,
        el,
        parent,
        parent_path,
        index,
        inherited,
        hover_within,
        sx_expect,
        taffy,
        tree,
        delta,
        undo,
        ctx,
    )
    .map(|slot| (slot, true))
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_reuse_virtual_list(
    el: &El,
    list_id: u64,
    parent: Option<types::NodeSlot>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<(SlotId, bool)> {
    let (inherited, hover_within) = inherited_for(
        parent,
        tree.slots_slice(),
        &tree.tables,
        motion,
        in_row,
        scale,
        ctx.foreground,
    );
    if let Some(flat) = ctx.committed_lists.get(&list_id) {
        return reuse_flattened_subtree(
            flat,
            el,
            parent,
            parent_path,
            index,
            inherited,
            hover_within,
            sx_expect,
            taffy,
            tree,
            delta,
            undo,
            ctx,
        )
        .map(|slot| (slot, false));
    }
    parked::try_splice_parked_list(
        el,
        list_id,
        parent,
        parent_path,
        index,
        inherited,
        hover_within,
        sx_expect,
        taffy,
        tree,
        delta,
        undo,
        ctx,
    )
    .map(|slot| (slot, true))
}
