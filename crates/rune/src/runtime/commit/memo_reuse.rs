//! Reusing a [`memo`](crate::memo)'s flattened `Node` slice and Taffy `NodeId` subtree across
//! commits when neither the memo's inputs, its root modifiers nor its inherited flatten state
//! changed, rebasing node paths and ids only when its parent path moved.
use super::*;

mod cache;
mod cache_commit;
mod clean_spans;
mod parked;
mod same;
mod siblings;
mod spans;
pub(crate) use cache::{CleanScrollport, MemoReuseCache};
pub(crate) use clean_spans::CleanApplySpan;
pub(in crate::runtime) use clean_spans::{any_outside_old_spans, for_each_outside_old_spans, is_in_clean_spans};
#[cfg_attr(not(any(feature = "virtual-list", test)), allow(unused_imports))]
pub(crate) use parked::{ParkedFlatSubtree, ParkedKey, ParkedSubtrees, ParkedVirtualMeta};
pub(in crate::runtime) use parked::stage_unmounted_for_park;
pub(in crate::runtime) use same::same_root_el;
pub(crate) use same::same_visual;
pub(crate) use siblings::{FlatTarget, SiblingSpanKey};
pub(in crate::runtime) use siblings::{SiblingReuse, attach_retained_sibling_plan, take_retained_sibling_candidate, try_reuse_sibling_range};
pub(crate) use spans::A11yReusedSpan;
pub(in crate::runtime) use spans::A11yReusedTracker;

/// Expected root style fields produced by `apply_scroll_x_child` (or untouched authored style when
/// `parent_sx.is_none()`), checked on live memo reuse and parked splices so direct children of
/// horizontal scroll viewports (`parent_sx.is_some()`) reuse/park soundly without altering
/// `InheritedFlatten`.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::runtime) struct ScrollXRootExpect {
    width: Dimension,
    flex_basis: Dimension,
    min_width: LengthPercentageAuto,
    flex_shrink_bits: u32,
    align_self: Option<AlignSelf>,
}

impl ScrollXRootExpect {
    #[inline]
    pub(in crate::runtime) fn from_style(style: &CompactStyle) -> Self {
        Self {
            width: style.size().width,
            flex_basis: style.flex_basis(),
            min_width: style.min_size().width,
            flex_shrink_bits: style.flex_shrink().to_bits(),
            align_self: style.align_self(),
        }
    }

    #[inline]
    pub(in crate::runtime) fn matches(self, style: &CompactStyle) -> bool {
        style.size().width == self.width
            && style.flex_basis() == self.flex_basis
            && style.min_size().width == self.min_width
            && style.flex_shrink().to_bits() == self.flex_shrink_bits
            && style.align_self() == self.align_self
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct InheritedFlatten {
    pub(in crate::runtime) motion: Spring,
    pub(in crate::runtime) in_row: RowLayout,
    pub(in crate::runtime) parent_is_stack: bool,
    pub(in crate::runtime) instant_changes: bool,
    pub(in crate::runtime) instant_entrances: bool,
    pub(in crate::runtime) hidden: bool,
    pub(in crate::runtime) inert: bool,
    /// The parent's `El::selection_enabled(false)` subtree.
    pub(in crate::runtime) selection_off: bool,
    pub(in crate::runtime) freeze_while_selected: bool,
    pub(in crate::runtime) in_secure: bool,
    /// The parent's flow (`El::dir`).
    pub(in crate::runtime) flow: crate::el::Flow,
    pub(in crate::runtime) directed: bool,
    pub(in crate::runtime) lang: Option<crate::text::Language>,
    pub(in crate::runtime) in_whole_rows: bool,
    pub(in crate::runtime) trace_namespace: Option<(&'static str, &'static str)>,
    pub(in crate::runtime) scale_bits: u32,
    /// The window's foreground (`Cx::foreground`), which a memo's uncoloured text took.
    pub(in crate::runtime) foreground: Option<Color>,
}

pub(crate) struct FlattenedMemo {
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) root_id: NodeId,
    pub(in crate::runtime) last_id: NodeId,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<(Anim, Anim)>,
    /// Cached slice capability flags (`HAS_INPUT | HAS_OVERFLOW | HAS_PIXEL_ASPECT | HAS_SECURE`)
    /// computed once when committed so `reuse_flattened_slice` avoids 4 separate pre-scans.
    pub(in crate::runtime) flags: u8,
}

impl FlattenedMemo {
    pub(in crate::runtime) const HAS_INPUT: u8 = 1 << 0;
    pub(in crate::runtime) const HAS_OVERFLOW: u8 = 1 << 1;
    pub(in crate::runtime) const HAS_PIXEL_ASPECT: u8 = 1 << 2;
    pub(in crate::runtime) const HAS_SECURE: u8 = 1 << 3;

    #[inline]
    pub(in crate::runtime) fn slice_flags(slice: &[Node]) -> u8 {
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
    pub(in crate::runtime) const fn has_input(&self) -> bool {
        (self.flags & Self::HAS_INPUT) != 0
    }

    #[inline(always)]
    pub(in crate::runtime) const fn has_overflow(&self) -> bool {
        (self.flags & Self::HAS_OVERFLOW) != 0
    }

    #[inline(always)]
    pub(in crate::runtime) const fn has_pixel_aspect(&self) -> bool {
        (self.flags & Self::HAS_PIXEL_ASPECT) != 0
    }

    #[inline(always)]
    pub(in crate::runtime) const fn has_secure(&self) -> bool {
        (self.flags & Self::HAS_SECURE) != 0
    }
}

pub(crate) struct PendingFlat {
    pub(in crate::runtime) target: FlatTarget,
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<(Anim, Anim)>,
}

#[derive(Clone, Copy)]
pub(crate) struct ReusedSpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) same_path: bool,
    /// `true` only when every slot in `old_start..old_start + len` holds a `Node::moved_stub`,
    /// allowing `clear_old_nodes` to skip `drop_in_place` across the entire span.
    /// A `same_path` committing span with `input` nodes sets `moved: false` because input slots
    /// stay cloned in `old_nodes` while non-input siblings move as stubs; `restore_moved_nodes`
    /// checks `is_moved_stub()` per slot on all `same_path` spans.
    pub(in crate::runtime) moved: bool,
}

pub(in crate::runtime) struct MemoFlattenCtx<'a> {
    pub(in crate::runtime) old_nodes: &'a mut [Node],
    pub(in crate::runtime) old_present_len: usize,
    pub(in crate::runtime) old_node_index: &'a NodeIndex,
    pub(in crate::runtime) old_cursor: usize,
    pub(in crate::runtime) committing: bool,
    pub(in crate::runtime) committed: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) committed_lists: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) committed_siblings: Option<&'a HashMap<SiblingSpanKey, FlattenedMemo>>,
    pub(in crate::runtime) parked: Option<(&'a ParkedSubtrees, u64)>,
    pub(in crate::runtime) retained: Option<&'a crate::memo::retained::RetainedRegistry>,
    pub(in crate::runtime) pending: Vec<PendingFlat>,
    pub(in crate::runtime) reused: Vec<ReusedSpan>,
    pub(in crate::runtime) path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    pub(in crate::runtime) next_id: &'a mut u64,
    pub(in crate::runtime) tables: &'a mut types::NodeTables,
    /// What text, icons and text fields without their own colour draw in (`Cx::foreground`).
    pub(in crate::runtime) foreground: Option<Color>,
    /// Runtime live clock and frame time for sampling `&Tween<f32>` live size bindings during flatten.
    pub(in crate::runtime) live_clock: Option<(&'a Arc<()>, f64)>,
    /// True when the commit lands running motion (`tx.commit.lands()`), so smoothed live sizes snap to target.
    pub(in crate::runtime) lands: bool,
    /// Set when flattening falls through on an unexpanded `HAS_VIRTUAL` memo placeholder whose
    /// virtual lists `keeps_windows` skipped populating.
    pub(in crate::runtime) missed_virtual_memo: bool,
    pub(in crate::runtime) frozen_texts: Option<&'a crate::runtime::selectable::freeze::FrozenMap>,
    pub(in crate::runtime) frozen_applied: usize,
}

pub(in crate::runtime) fn inherited_for(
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

pub(super) fn path_matches(old_path: &str, parent_path: &str, key: Option<&str>, index: usize) -> bool {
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
pub(in crate::runtime) fn nodes_reusable(slice: &[Node]) -> bool {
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
                n.target = [0.0; 4];
                n.local = MRect::ZERO;
                n.clear_inset();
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
pub(super) fn clone_reused_node(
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
        n.epoch = crate::runtime::paint_keep::next_epoch();
    }
    n.clear_commit_marks();
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false });
    n.set_parent(if k == 0 { parent } else { old.parent().map(|p| new_start + (p - flat_start)) });
    n.target = [0.0; 4];
    n.local = MRect::ZERO;
    n.clear_inset();
    n.clear_run_layout();
    n
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_memo(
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
pub(in crate::runtime) fn try_reuse_virtual_list(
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
pub(in crate::runtime) fn restore_moved_nodes(
    old_nodes: &mut [Node],
    nodes: &mut [Node],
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
            let same_box = (n.local == MRect::ZERO && n.has_zero_inset())
                || (n.local.w == stub.local.w && n.local.h == stub.local.h && n.same_inset_bits(stub));
            (n.parent_idx, n.target, n.local) = (stub.parent_idx, stub.target, stub.local);
            n.copy_inset_from(stub);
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

#[cfg(test)]
#[path = "../memo_reuse_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../memo_reuse_live_text_tests.rs"]
mod live_text_tests;
#[cfg(test)]
#[path = "../memo_reuse_scaling_tests.rs"]
mod scaling_tests;
#[cfg(test)]
#[path = "wrap_glide_reuse_tests.rs"]
mod wrap_glide_reuse_tests;
