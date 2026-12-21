//! Scroll-only accessibility commit batch types and in-place transaction application.

use std::collections::{HashMap, hash_map::Entry};

use rune_a11y::{
    A11yTree as CanonicalTree, Affine, BridgeChangeHandler, DetachMode, Node as AkNode,
    NodeId as AkId, Rect as AkRect, TreeTx, UpdateKind,
};
use rune_core::SmallVec;

use crate::runtime::semantic::hooks::{Changes, split_id};

use super::CommitOutcome;

/// Inline capacity for batch-local scratch buffers so typical small scroll batches avoid heap
/// allocations entirely while larger batches reuse spilled capacity across iterations.
const SCRATCH_INLINE: usize = 16;

/// Minimum `out_delta` length (strictly exceeded, after one prior probe) before indexing delta
/// positions with a SipHash [`HashMap`].
const OUT_DELTA_INDEX_THRESHOLD: usize = 8;

/// Maximum `new_kids` length pruned with direct linear membership checks in `collect_removed_kids`.
const LINEAR_PRUNE_THRESHOLD: usize = 8;

/// Scroll viewport entry extracted on the UI thread for [`super::A11yCommitBatch::ScrolledOnly`].
#[doc(hidden)]
pub struct ScrollScroller {
    #[doc(hidden)] pub id: AkId,
    #[doc(hidden)] pub node: AkNode,
    #[doc(hidden)] pub lbox: AkId,
    #[doc(hidden)] pub sticky_text: Option<Vec<(AkId, AkNode)>>,
    #[doc(hidden)] pub target_print: u64,
}

/// Sticky-subtree element entry extracted on the UI thread for
/// [`super::A11yCommitBatch::ScrolledOnly`].
#[doc(hidden)]
pub struct ScrollSticky {
    #[doc(hidden)] pub id: AkId,
    #[doc(hidden)] pub node: AkNode,
    #[doc(hidden)] pub new_bounds: Option<AkRect>,
    #[doc(hidden)] pub new_tf: Option<Affine>,
    #[doc(hidden)] pub lbox: AkId,
    #[doc(hidden)] pub has_text: bool,
    #[doc(hidden)] pub origin_changed: bool,
    #[doc(hidden)] pub sticky_text: Option<Vec<(AkId, AkNode)>>,
    #[doc(hidden)] pub target_print: u64,
    #[doc(hidden)] pub sync_print: bool,
}

/// Rebuilt long-field `lines_box_id` entry extracted for [`super::A11yCommitBatch::ScrolledOnly`].
#[doc(hidden)]
pub struct ScrollLongField {
    #[doc(hidden)] pub box_id: AkId,
    #[doc(hidden)] pub box_print: u64,
    #[doc(hidden)] pub nodes: Vec<(AkId, AkNode)>,
}

/// Self-contained `Send`able scroll-only transaction extracted without locking
/// [`rune_a11y::SharedA11yTree`].
#[doc(hidden)]
pub struct ScrollBatch {
    #[doc(hidden)] pub focus: AkId,
    #[doc(hidden)] pub pass: u32,
    #[doc(hidden)] pub scrollers: Vec<ScrollScroller>,
    #[doc(hidden)] pub sticky: Vec<ScrollSticky>,
    #[doc(hidden)] pub long_fields: Vec<ScrollLongField>,
}

/// Lazy lookup state for `out_delta` within one [`apply_scroll_batch`] call.
///
/// Maps each [`AkId`] to its first-occurrence slot so repeated updates overwrite in place and
/// preserve exact relative ordering. Uses standard SipHash because accessibility IDs may derive
/// from user-authored keys or paths.
#[derive(Default)]
enum OutDeltaIndex {
    #[default]
    Unprobed,
    Linear,
    Indexed(HashMap<AkId, usize>),
}

/// Strictly batch-local reusable scratch buffers hoisted above the loops in [`apply_scroll_batch`].
#[derive(Default)]
struct ScrollApplyScratch {
    elem_kids: SmallVec<AkId, SCRATCH_INLINE>,
    stack: SmallVec<AkId, SCRATCH_INLINE>,
    remove_ids: SmallVec<AkId, SCRATCH_INLINE>,
    sorted_ids: SmallVec<u64, SCRATCH_INLINE>,
    new_kids: SmallVec<AkId, SCRATCH_INLINE>,
    out_delta_index: OutDeltaIndex,
}

struct StickyTextUpdate {
    id: AkId,
    parent_template: AkNode,
    new_bounds: Option<Option<AkRect>>,
    lbox: AkId,
    target_print: u64,
    pass: u32,
    built: Vec<(AkId, AkNode)>,
}

#[inline]
fn apply_scroll_attrs(old: &AkNode, built: &mut AkNode) {
    if let Some(size) = old.size_of_set() {
        built.set_size_of_set(size);
    }
    if let Some(pos) = old.position_in_set() {
        built.set_position_in_set(pos);
    }
    if let Some(ls) = old.list_style() {
        built.set_list_style(ls);
    }
    if let Some(rows) = old.row_count() {
        built.set_row_count(rows);
    }
    if let Some(row) = old.row_index() {
        built.set_row_index(row);
    }
    if built.text_selection().is_none()
        && let Some(&sel) = old.text_selection()
    {
        built.set_text_selection(sel);
    }
}

#[cold]
#[inline(never)]
fn build_out_delta_index(out: &[(AkId, AkNode)]) -> HashMap<AkId, usize> {
    let mut map = HashMap::with_capacity(out.len().saturating_add(1));
    for (pos, (key, _)) in out.iter().enumerate() {
        map.entry(*key).or_insert(pos);
    }
    map
}

#[inline]
fn push_out_delta(
    out: &mut Option<&mut Vec<(AkId, AkNode)>>,
    id: AkId,
    node: &AkNode,
    index: &mut OutDeltaIndex,
) {
    let Some(out) = out.as_deref_mut() else {
        return;
    };
    if matches!(index, OutDeltaIndex::Linear) && out.len() > OUT_DELTA_INDEX_THRESHOLD {
        *index = OutDeltaIndex::Indexed(build_out_delta_index(out));
    }
    match index {
        OutDeltaIndex::Indexed(map) => match map.entry(id) {
            Entry::Occupied(entry) => {
                out[*entry.get()].1 = node.clone();
            }
            Entry::Vacant(entry) => {
                entry.insert(out.len());
                out.push((id, node.clone()));
            }
        },
        OutDeltaIndex::Unprobed | OutDeltaIndex::Linear => {
            *index = OutDeltaIndex::Linear;
            if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == id) {
                *existing = node.clone();
            } else {
                out.push((id, node.clone()));
            }
        }
    }
}

/// Appends every element of `old_kids` absent from `new_kids` into `to_remove`, preserving exact
/// `old_kids` order and multiplicity. Uses an `O(L)` two-pointer scan when both slices are sorted
/// in ascending order, falling back to `binary_search` (sorting a reusable `u64` copy when
/// `new_kids` is unsorted) so direct callers with unsorted public `ScrollLongField` data stay
/// exact without degrading to `O(L^2)`.
fn collect_removed_kids(
    old_kids: &[AkId],
    new_kids: &[AkId],
    to_remove: &mut SmallVec<AkId, SCRATCH_INLINE>,
    sorted_new: &mut SmallVec<u64, SCRATCH_INLINE>,
) {
    to_remove.clear();
    if old_kids.is_empty() || old_kids == new_kids {
        return;
    }
    if new_kids.is_empty() {
        to_remove.extend_from_slice(old_kids);
        return;
    }
    if new_kids.len() <= LINEAR_PRUNE_THRESHOLD || old_kids.len() == 1 {
        for &old_kid in old_kids {
            if !new_kids.contains(&old_kid) {
                to_remove.push(old_kid);
            }
        }
        return;
    }
    let new_sorted = new_kids.is_sorted();
    if new_sorted && old_kids.is_sorted() {
        let mut new_idx = 0;
        for &old_kid in old_kids {
            while new_idx < new_kids.len() && new_kids[new_idx] < old_kid {
                new_idx += 1;
            }
            if new_kids.get(new_idx) != Some(&old_kid) {
                to_remove.push(old_kid);
            }
        }
        return;
    }
    if new_sorted {
        for &old_kid in old_kids {
            if new_kids.binary_search(&old_kid).is_err() {
                to_remove.push(old_kid);
            }
        }
        return;
    }
    sorted_new.clear();
    sorted_new.extend(new_kids.iter().map(|id| id.0));
    rune_core::sort::sort_u64(sorted_new.as_mut_slice());
    for &old_kid in old_kids {
        if sorted_new.binary_search(&old_kid.0).is_err() {
            to_remove.push(old_kid);
        }
    }
}

fn apply_sticky_text(
    tx: &mut TreeTx<'_>,
    update: StickyTextUpdate,
    changes: &mut Changes,
    out_delta: &mut Option<&mut Vec<(AkId, AkNode)>>,
    scratch: &mut ScrollApplyScratch,
) {
    let StickyTextUpdate {
        id,
        mut parent_template,
        new_bounds,
        lbox,
        target_print,
        pass,
        built,
    } = update;
    let Some(old) = tx.entry(id) else {
        return;
    };
    let old_pass = old.pass;
    scratch.elem_kids.clear();
    scratch.stack.clear();
    for &c in old.node.children() {
        if split_id(c).1 == 0 {
            scratch.elem_kids.push(c);
        } else if c != lbox {
            scratch.stack.push(c);
        }
    }
    scratch.remove_ids.clear();
    while let Some(k) = scratch.stack.pop() {
        scratch.remove_ids.push(k);
        if let Some(sub) = tx.entry(k) {
            scratch.stack.extend(
                sub.node
                    .children()
                    .iter()
                    .copied()
                    .filter(|&c| split_id(c).1 != 0 && c != lbox),
            );
        }
    }
    scratch.sorted_ids.clear();
    if !scratch.remove_ids.is_empty() {
        scratch
            .sorted_ids
            .extend(built.iter().skip(1).map(|(sid, _)| sid.0));
        if scratch.sorted_ids.len() > 1 && !scratch.sorted_ids.is_sorted() {
            rune_core::sort::sort_u64(scratch.sorted_ids.as_mut_slice());
        }
    }
    let first_kids = built.first().map_or(&[][..], |(_, n)| n.children());
    scratch.new_kids.clear();
    scratch
        .new_kids
        .reserve(first_kids.len().saturating_add(scratch.elem_kids.len()));
    scratch.new_kids.extend_from_slice(first_kids);
    scratch.new_kids.extend_from_slice(scratch.elem_kids.as_slice());
    let new_sel = built.first().and_then(|(_, n)| n.text_selection().copied());
    let (bounds_changed, kids_changed, sel_changed) = {
        let old = tx.entry(id).expect("checked present above");
        (
            new_bounds.is_some_and(|bounds| old.node.bounds() != bounds),
            old.node.children() != scratch.new_kids.as_slice(),
            new_sel.is_some_and(|sel| old.node.text_selection() != Some(&sel)),
        )
    };
    let parent_changed = bounds_changed || kids_changed || sel_changed;
    if bounds_changed {
        changes.moved = true;
    }
    if kids_changed {
        changes.structure = true;
    }
    if parent_changed {
        if let Some(bounds) = new_bounds {
            match bounds {
                Some(b) => parent_template.set_bounds(b),
                None => parent_template.clear_bounds(),
            }
        }
        if let Some(old) = tx.entry(id) {
            apply_scroll_attrs(&old.node, &mut parent_template);
        }
        parent_template.set_children(scratch.new_kids.as_slice().to_vec());
        if sel_changed && let Some(sel) = new_sel {
            parent_template.set_text_selection(sel);
        }
        push_out_delta(out_delta, id, &parent_template, &mut scratch.out_delta_index);
        let up = tx.upsert(id, parent_template, target_print, old_pass, false);
        changes.structure |= up.structure_changed;
        changes.moved |= up.moved;
    } else {
        tx.set_print(id, target_print);
    }
    for &old_k in &scratch.remove_ids {
        if scratch.sorted_ids.binary_search(&old_k.0).is_err() && tx.remove_known(old_k) {
            changes.structure = true;
        }
    }
    for (sub_id, sub_node) in built.into_iter().skip(1) {
        let will_emit = tx.entry(sub_id).is_none_or(|o| o.node != sub_node);
        if will_emit {
            push_out_delta(out_delta, sub_id, &sub_node, &mut scratch.out_delta_index);
        }
        let up = tx.upsert(sub_id, sub_node, target_print, pass, true);
        if !will_emit {
            tx.set_print(sub_id, target_print);
        }
        changes.structure |= up.structure_changed;
        changes.moved |= up.moved;
    }
}

pub(super) fn apply_scroll_batch(
    batch: ScrollBatch,
    a11y_tree: &mut CanonicalTree,
    handler: &mut dyn BridgeChangeHandler,
    mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
) -> CommitOutcome {
    let mut outcome = CommitOutcome::default();
    let pass = batch.pass;
    a11y_tree.transact(
        UpdateKind::ScrolledOnly,
        DetachMode::Explicit,
        batch.focus,
        |tx| {
            let mut scratch = ScrollApplyScratch::default();
            for sc in batch.scrollers {
                let template = sc.sticky_text.as_ref().map(|_| sc.node.clone());
                let mut built = sc.node;
                let (old_pass, changed) = {
                    let Some(old) = tx.entry(sc.id) else {
                        continue;
                    };
                    built.set_children(old.node.children().to_vec());
                    apply_scroll_attrs(&old.node, &mut built);
                    (old.pass, old.node != built)
                };
                if changed {
                    outcome.changes.moved = true;
                    push_out_delta(&mut out_delta, sc.id, &built, &mut scratch.out_delta_index);
                    let up = tx.upsert(sc.id, built, sc.target_print, old_pass, false);
                    outcome.changes.structure |= up.structure_changed;
                    outcome.changes.moved |= up.moved;
                } else {
                    tx.set_print(sc.id, sc.target_print);
                }
                if let (Some(sticky_text), Some(template)) = (sc.sticky_text, template) {
                    apply_sticky_text(
                        tx,
                        StickyTextUpdate {
                            id: sc.id,
                            parent_template: template,
                            new_bounds: None,
                            lbox: sc.lbox,
                            target_print: sc.target_print,
                            pass,
                            built: sticky_text,
                        },
                        &mut outcome.changes,
                        &mut out_delta,
                        &mut scratch,
                    );
                }
            }
            for st in batch.sticky {
                let (old_pass, bounds_same) = {
                    let Some(old) = tx.entry(st.id) else {
                        continue;
                    };
                    (
                        old.pass,
                        old.node.bounds() == st.new_bounds
                            && old.node.transform() == st.new_tf.as_ref(),
                    )
                };
                if !st.has_text {
                    if !bounds_same {
                        let mut built = st.node;
                        match st.new_bounds {
                            Some(b) => built.set_bounds(b),
                            None => built.clear_bounds(),
                        }
                        if let Some(old) = tx.entry(st.id) {
                            built.set_children(old.node.children().to_vec());
                            apply_scroll_attrs(&old.node, &mut built);
                        }
                        push_out_delta(&mut out_delta, st.id, &built, &mut scratch.out_delta_index);
                        let up = tx.upsert(st.id, built, st.target_print, old_pass, false);
                        outcome.changes.structure |= up.structure_changed;
                        outcome.changes.moved = true;
                    } else if st.sync_print {
                        tx.set_print(st.id, st.target_print);
                    }
                } else if !bounds_same || st.origin_changed {
                    if let Some(sticky_text) = st.sticky_text {
                        apply_sticky_text(
                            tx,
                            StickyTextUpdate {
                                id: st.id,
                                parent_template: st.node,
                                new_bounds: Some(st.new_bounds),
                                lbox: st.lbox,
                                target_print: st.target_print,
                                pass,
                                built: sticky_text,
                            },
                            &mut outcome.changes,
                            &mut out_delta,
                            &mut scratch,
                        );
                    } else if st.sync_print {
                        tx.set_print(st.id, st.target_print);
                    }
                } else if st.sync_print {
                    tx.set_print(st.id, st.target_print);
                }
            }
            for lf in batch.long_fields {
                let new_kids: &[AkId] = lf.nodes.first().map_or(&[][..], |(_, b)| b.children());
                scratch.remove_ids.clear();
                if let Some(old_box) = tx.entry(lf.box_id) {
                    collect_removed_kids(
                        old_box.node.children(),
                        new_kids,
                        &mut scratch.remove_ids,
                        &mut scratch.sorted_ids,
                    );
                }
                for &rem_id in &scratch.remove_ids {
                    if tx.remove_known(rem_id) {
                        outcome.changes.structure = true;
                    }
                }
                for (id, built_node) in lf.nodes {
                    let will_emit = tx.entry(id).is_none_or(|old| old.node != built_node);
                    if will_emit {
                        push_out_delta(
                            &mut out_delta,
                            id,
                            &built_node,
                            &mut scratch.out_delta_index,
                        );
                    }
                    let up = tx.upsert(id, built_node, lf.box_print, pass, true);
                    if !will_emit {
                        tx.set_print(id, lf.box_print);
                    }
                    outcome.changes.structure |= up.structure_changed;
                    outcome.changes.moved |= up.moved;
                }
            }
        },
        handler,
    );
    outcome
}
