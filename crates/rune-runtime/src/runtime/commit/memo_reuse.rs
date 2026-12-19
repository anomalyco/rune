//! Reusing a [`memo`](crate::memo)'s flattened `Node` slice and Taffy `NodeId` subtree across
//! commits when neither the memo's inputs, its root modifiers nor its inherited flatten state
//! changed, rebasing node paths and ids only when its parent path moved.
use super::*;

#[doc(hidden)] pub mod cache;
#[doc(hidden)] pub mod cache_commit;
#[doc(hidden)] pub mod clean_spans;
#[doc(hidden)] pub mod parked;
#[doc(hidden)] pub mod same;
#[doc(hidden)] pub mod siblings;
#[doc(hidden)] pub mod spans;
#[doc(hidden)] pub use cache::{CleanScrollport, MemoReuseCache};
#[doc(hidden)] pub use clean_spans::CleanApplySpan;
#[doc(hidden)] pub use clean_spans::{any_outside_old_spans, for_each_outside_old_spans, is_in_clean_spans};
#[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(unused_imports))]
#[doc(hidden)] pub use parked::{ParkedFlatSubtree, ParkedKey, ParkedSubtrees, ParkedVirtualMeta};
#[doc(hidden)] pub use parked::stage_unmounted_for_park;
#[doc(hidden)] pub use same::same_root_el;
#[doc(hidden)] pub use same::same_visual;
#[doc(hidden)] pub use siblings::{FlatTarget, SiblingSpanKey};
#[doc(hidden)] pub use siblings::{SiblingReuse, attach_retained_sibling_plan, take_retained_sibling_candidate, try_reuse_sibling_range};
#[doc(hidden)] pub use spans::A11yReusedSpan;
#[doc(hidden)] pub use spans::A11yReusedTracker;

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
    #[doc(hidden)] pub in_whole_rows: bool,
    #[doc(hidden)] pub trace_namespace: Option<(&'static str, &'static str)>,
    #[doc(hidden)] pub scale_bits: u32,
    /// The window's foreground (`Cx::foreground`), which a memo's uncoloured text took.
    #[doc(hidden)] pub foreground: Option<Color>,
}

#[doc(hidden)] pub struct FlattenedMemo {
    #[doc(hidden)] pub start: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub root_id: NodeId,
    #[doc(hidden)] pub last_id: NodeId,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
    /// Cached slice capability flags (`HAS_INPUT | HAS_OVERFLOW | HAS_PIXEL_ASPECT | HAS_SECURE`)
    /// computed once when committed so `reuse_flattened_slice` avoids 4 separate pre-scans.
    #[doc(hidden)] pub flags: u8,
}

impl FlattenedMemo {
    #[doc(hidden)] pub const HAS_INPUT: u8 = 1 << 0;
    #[doc(hidden)] pub const HAS_OVERFLOW: u8 = 1 << 1;
    #[doc(hidden)] pub const HAS_PIXEL_ASPECT: u8 = 1 << 2;
    #[doc(hidden)] pub const HAS_SECURE: u8 = 1 << 3;

    #[inline]
    #[doc(hidden)] pub fn slice_flags(slice: &[Node]) -> u8 {
        let mut flags = 0u8;
        for n in slice {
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
}

#[doc(hidden)] pub struct PendingFlat {
    #[doc(hidden)] pub target: FlatTarget,
    #[doc(hidden)] pub start: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ReusedSpan {
    #[doc(hidden)] pub new_start: usize,
    #[doc(hidden)] pub old_start: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub same_path: bool,
    /// `true` only when every slot in `old_start..old_start + len` holds a `Node::moved_stub`,
    /// allowing `clear_old_nodes` to skip `drop_in_place` across the entire span.
    /// A `same_path` committing span with `input` nodes sets `moved: false` because input slots
    /// stay cloned in `old_nodes` while non-input siblings move as stubs; `restore_moved_nodes`
    /// checks `is_moved_stub()` per slot on all `same_path` spans.
    #[doc(hidden)] pub moved: bool,
}

#[doc(hidden)] pub struct MemoFlattenCtx<'a> {
    #[doc(hidden)] pub old_nodes: &'a mut [Node],
    #[doc(hidden)] pub old_present_len: usize,
    #[doc(hidden)] pub old_node_index: &'a NodeIndex,
    #[doc(hidden)] pub old_cursor: usize,
    #[doc(hidden)] pub committing: bool,
    #[doc(hidden)] pub committed: &'a HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub committed_lists: &'a HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub committed_siblings: Option<&'a HashMap<SiblingSpanKey, FlattenedMemo>>,
    #[doc(hidden)] pub parked: Option<(&'a ParkedSubtrees, u64)>,
    #[doc(hidden)] pub retained: Option<&'a crate::memo::retained::RetainedRegistry>,
    #[doc(hidden)] pub pending: Vec<PendingFlat>,
    #[doc(hidden)] pub reused: Vec<ReusedSpan>,
    #[doc(hidden)] pub path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    #[doc(hidden)] pub next_id: &'a mut u64,
    #[doc(hidden)] pub tables: &'a mut types::NodeTables,
    #[doc(hidden)] pub prev_overrides: Option<&'a HashMap<NodeId, MRect>>,
    #[doc(hidden)] pub hidden_boxes: &'a [(NodeId, rune_layout::BoxLayout)],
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
            in_whole_rows: parent.is_some_and(|p| nodes[p].in_whole_rows()),
            trace_namespace,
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

/// Whether freshly flattened virtual-row nodes can be reused across commits without breaking
/// secure-text, modal, anchor, aspect-fit, or non-virtual growth invariants.
#[doc(hidden)] pub fn nodes_reusable(slice: &[Node]) -> bool {
    slice.iter().all(|n| {
        !n.is_secure()
            && !n.virtual_items()
            && n.handlers.get().is_none_or(|h| h.modal.is_none())
            && n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
                r.aspect_fit.is_none()
                    && r.above.is_none()
                    && r.portal.is_none()
                    && (r.growth.is_none() || n.virtual_list())
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn reuse_flattened_slice(
    flat: &FlattenedMemo,
    allow_rebase: bool,
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let end = flat.start.checked_add(flat.len)?;
    if flat.len == 0 || end > ctx.old_present_len || end > ctx.old_nodes.len() {
        return None;
    }
    let old_slice = &ctx.old_nodes[flat.start..end];
    if old_slice[0].is_moved_stub() || old_slice[0].path.is_empty() || old_slice[0].id != flat.root_id || old_slice[flat.len - 1].id != flat.last_id {
        return None;
    }
    // By value: a view that sets `hover_motion_within` above the memo builds a new pair each time.
    if flat.inherited != inherited || flat.hover_within != hover_within {
        return None;
    }
    if el.key.as_deref() != old_slice[0].key.as_deref() {
        return None;
    }
    let old_root_path = old_slice[0].path.as_str();
    let same_path = path_matches(old_root_path, parent_path, el.key.as_deref(), index);
    let has_input = flat.has_input();
    if !same_path && (!allow_rebase || has_input) {
        return None;
    }
    if has_input && flat.has_secure() {
        return None;
    }
    let check_pixel_aspect = flat.has_pixel_aspect();
    let mut has_overflow = flat.has_overflow();
    #[cfg(debug_assertions)]
    let (mut dbg_input, mut dbg_pixel_aspect) = (false, false);
    for old in old_slice {
        if old.is_moved_stub() || old.path.is_empty() || !taffy.can_reuse(old.id.0, old.taffy) {
            return None;
        }
        // Rebasing clones the old nodes. Mount fresh links rather than sharing their poses
        // with the old path (which may still be painting an exit).
        if !same_path && old.vis.shape_builder.as_ref().is_some_and(|b| b.link().is_some()) {
            return None;
        }
        // `sync_focus` (`input/focus/set.rs`) can promote an already-mounted input to secure in
        // place without updating `FlattenedMemo::flags`; re-check inline whenever the slice holds
        // any input so dynamically promoted secure inputs never pass reuse.
        if has_input && old.is_secure() {
            return None;
        }
        // `live_size` or `relayout` can push an inset into table overflow after `commit_flattened`;
        // checking the inline `u8` indices here keeps `has_overflow` exact without an extra scan.
        if !has_overflow && old.has_table_overflow() {
            has_overflow = true;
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
        #[cfg(debug_assertions)]
        {
            dbg_input |= old.input.is_some();
            dbg_pixel_aspect |= old.cold.get().and_then(|c| c.pixel_aspect).is_some();
        }
    }
    #[cfg(debug_assertions)]
    {
        debug_assert_eq!(has_input, dbg_input, "FlattenedMemo::HAS_INPUT out of sync");
        debug_assert_eq!(check_pixel_aspect, dbg_pixel_aspect, "FlattenedMemo::HAS_PIXEL_ASPECT out of sync");
    }
    if let Some(exp) = sx_expect
        && !exp.matches(taffy.style(old_slice[0].taffy))
    {
        return None;
    }
    let new_start = nodes.len();
    let can_move = same_path && ctx.committing;
    // Clone only `old.input.is_some()` (or rare table-overflow) slots in a `same_path`
    // committing slice so `sync_requested_focus`, `apply`, and `restore_moved_nodes` keep
    // complete prior state while moving all other siblings via zero-alloc `Node::take_moved`.
    let mut moved = can_move && !has_input && !has_overflow;
    let root_taffy = old_slice[0].taffy;

    if can_move {
        taffy.reuse_slots_iter(
            ctx.old_nodes[flat.start..end].iter().map(|n| n.taffy),
            new_start as u32,
        );
        for k in 0..flat.len {
            let slot = &mut ctx.old_nodes[flat.start + k];
            let n = if has_input && slot.input.is_some() {
                clone_reused_node(slot, k, new_start, flat.start, parent, el, slot.id, None)
            } else {
                let mut n = if has_overflow && slot.has_table_overflow() {
                    moved = false;
                    Node::clone_moved(slot)
                } else {
                    Node::take_moved(slot)
                };
                n.set_scale_track(false);
                n.set_group_fade(false);
                n.set_virtual_mount(if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false });
                n.set_parent(if k == 0 { parent } else { n.parent().map(|p| new_start + (p - flat.start)) });
                // Keep prior `target`/`local`/`inset` intact (stubs retain copies for
                // `restore_moved_nodes`) so unchanged reused spans skip zeroing and copying them
                // back in `place_with_reused_inner`; any newly placed slot overwrites all three.
                n
            };
            nodes.push(n);
        }
    } else if same_path {
        taffy.reuse_slots_iter(old_slice.iter().map(|n| n.taffy), new_start as u32);
        for (k, old) in old_slice.iter().enumerate() {
            nodes.push(clone_reused_node(old, k, new_start, flat.start, parent, el, old.id, None));
        }
    } else {
        let new_root_path = node_path(parent_path, el.key.as_deref(), index);
        let mut rebased = Vec::with_capacity(flat.len);
        for (k, old) in old_slice.iter().enumerate() {
            let path = if k == 0 {
                new_root_path.clone()
            } else {
                let tail = &old.path[old_root_path.len()..];
                let mut s = String::with_capacity(new_root_path.len() + tail.len());
                s.push_str(&new_root_path);
                s.push_str(tail);
                s
            };
            if ctx.path_ids.get(path.as_str()).is_some_and(|id| taffy.is_used_this_commit(id.0)) {
                return None;
            }
            rebased.push(path);
        }
        let mut new_paths = Vec::with_capacity(flat.len);
        let mut new_ids = Vec::with_capacity(flat.len);
        for path in rebased {
            let (shared, id) = match ctx.path_ids.get_key_value(path.as_str()) {
                Some((existing, &id)) => (existing.clone(), id),
                None => {
                    let shared = types::NodePath::from(path);
                    let id = NodeId(*ctx.next_id);
                    *ctx.next_id += 1;
                    ctx.path_ids.insert(shared.clone(), id);
                    (shared, id)
                }
            };
            new_paths.push(shared);
            new_ids.push(id);
        }
        taffy.rekey_and_reuse_batch(
            old_slice
                .iter()
                .zip(new_ids.iter())
                .enumerate()
                .map(|(k, (old, new_id))| (old.id.0, new_id.0, old.taffy, (new_start + k) as u32)),
        );
        for (k, ((old, path), id)) in old_slice.iter().zip(new_paths).zip(new_ids).enumerate() {
            nodes.push(clone_reused_node(old, k, new_start, flat.start, parent, el, id, Some(path)));
        }
    }

    if same_path {
        ctx.old_cursor = end;
    }
    // `flat` already lives in `committed` / `committed_lists`; `commit_flattened` rebases it
    // (and any nested memos inside it) in place from this `ReusedSpan` without re-inserting it.
    ctx.reused.push(ReusedSpan {
        new_start,
        old_start: flat.start,
        len: flat.len,
        same_path,
        moved,
    });
    Some(root_taffy)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn clone_reused_node(
    old: &Node,
    k: usize,
    new_start: usize,
    flat_start: usize,
    parent: Option<usize>,
    el: &El,
    id: NodeId,
    path: Option<types::NodePath>,
) -> Node {
    let keep_live = old.text().is_some_and(|t| t.cold.live.is_some());
    let keep_paragraphs = path.is_none() && matches!(old.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)));
    let mut n = old.clone();
    n.id = id;
    if let Some(path) = path {
        n.path = path;
    }
    if !keep_live {
        if !keep_paragraphs {
            n.set_text_layout(None);
        }
        n.set_elided(None);
        n.clear_tabular_layout();
    }
    if old.input.is_some() {
        n.epoch = crate::runtime::paint::state::next_epoch();
    }
    n.clear_commit_marks();
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false });
    n.set_parent(if k == 0 { parent } else { old.parent().map(|p| new_start + (p - flat_start)) });
    n.target = [0.0; 4];
    n.geom_flags = types::NodeGeomFlags::ZERO;
    n.clear_run_layout();
    n
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_reuse_memo(
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<(SlotId, bool)> {
    let built = el.memo_built()?;
    if !built.reusable || !same_root_el(el, built, false) {
        return None;
    }
    let (inherited, hover_within) = inherited_for(parent, nodes, ctx.tables, motion, in_row, scale, ctx.foreground);
    if let Some(flat) = ctx.committed.get(&built.id) {
        return reuse_flattened_slice(flat, !built.has_path_bind, el, parent, parent_path, index, inherited, hover_within, sx_expect, taffy, nodes, ctx).map(|slot| (slot, false));
    }
    parked::try_splice_parked_memo(built, el, parent, parent_path, index, inherited, hover_within, sx_expect, taffy, nodes, ctx).map(|slot| (slot, true))
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_reuse_virtual_list(
    el: &El,
    list_id: u64,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<(SlotId, bool)> {
    let (inherited, hover_within) = inherited_for(parent, nodes, ctx.tables, motion, in_row, scale, ctx.foreground);
    if let Some(flat) = ctx.committed_lists.get(&list_id) {
        return reuse_flattened_slice(flat, false, el, parent, parent_path, index, inherited, hover_within, sx_expect, taffy, nodes, ctx).map(|slot| (slot, false));
    }
    parked::try_splice_parked_list(el, list_id, parent, parent_path, index, inherited, hover_within, sx_expect, taffy, nodes, ctx).map(|slot| (slot, true))
}

/// Puts `moved` slices back into `old_nodes` with their pre-pass geometry and flags before a
/// virtual-window retry or a layout-read, focus or caret re-measure.
#[doc(hidden)] pub fn restore_moved_nodes(
    old_nodes: &mut [Node],
    nodes: &mut [Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    reused: &[ReusedSpan],
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
) {
    for span in reused.iter().filter(|s| s.moved || s.same_path) {
        for k in 0..span.len {
            let stub = &old_nodes[span.old_start + k];
            if !stub.is_moved_stub() {
                continue;
            }
            let n = &mut nodes[span.new_start + k];
            let (nw, nh) = new_geom.size(n);
            let (sw, sh) = old_geom.size(stub);
            let same_box = n.geom_flags.is_zero_box()
                || (nw == 0.0 && nh == 0.0 && new_geom.has_zero_inset(n))
                || (nw == sw && nh == sh && types::inset_bits_eq(new_geom.inset(n), old_geom.inset(stub)));
            (n.parent_idx, n.target, n.geom_flags) = (stub.parent_idx, stub.target, stub.geom_flags);
            n.set_scale_track(stub.scale_track());
            n.set_group_fade(stub.group_fade());
            if let Some((layout, _, _)) = departing_glides.remove(&n.id) {
                n.set_text_layout(Some(crate::text::TextLayout::Single(layout)));
                n.set_elided(None);
            } else if n.is_secure() {
                n.set_text_layout(None);
                n.set_elided(None);
            } else if !same_box {
                if !matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(_))) {
                    n.set_text_layout(None);
                }
                n.set_elided(None);
            }
            n.clear_run_layout();
            if !n.text().is_some_and(|t| t.cold.live.is_some()) { n.clear_tabular_layout(); }
            std::mem::swap(&mut old_nodes[span.old_start + k], n);
        }
    }
    departing_glides.clear();
}
