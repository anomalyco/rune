//! Scroll-only accessibility commit batch types and in-place transaction application.

use rune_a11y::{
    A11yTree as CanonicalTree, Affine, BridgeChangeHandler, DetachMode, Node as AkNode,
    NodeId as AkId, Rect as AkRect, TreeTx, UpdateKind,
};

use crate::runtime::semantic::hooks::{Changes, split_id};

use super::CommitOutcome;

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

#[inline]
fn push_out_delta(out: &mut Option<&mut Vec<(AkId, AkNode)>>, id: AkId, node: &AkNode) {
    if let Some(out) = out.as_deref_mut() {
        if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == id) {
            *existing = node.clone();
        } else {
            out.push((id, node.clone()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_sticky_text(
    tx: &mut TreeTx<'_>,
    id: AkId,
    mut parent_template: AkNode,
    new_bounds: Option<Option<AkRect>>,
    lbox: AkId,
    target_print: u64,
    pass: u32,
    built: Vec<(AkId, AkNode)>,
    changes: &mut Changes,
    out_delta: &mut Option<&mut Vec<(AkId, AkNode)>>,
) {
    let Some(old) = tx.entry(id) else {
        return;
    };
    let old_pass = old.pass;
    let elem_kids: Vec<AkId> = old
        .node
        .children()
        .iter()
        .copied()
        .filter(|&c| split_id(c).1 == 0)
        .collect();
    let mut stack: Vec<AkId> = old
        .node
        .children()
        .iter()
        .copied()
        .filter(|&c| split_id(c).1 != 0 && c != lbox)
        .collect();
    let mut old_sub_ids = Vec::new();
    while let Some(k) = stack.pop() {
        old_sub_ids.push(k);
        if let Some(sub) = tx.entry(k) {
            stack.extend(
                sub.node
                    .children()
                    .iter()
                    .copied()
                    .filter(|&c| split_id(c).1 != 0 && c != lbox),
            );
        }
    }
    let mut built_ids: Vec<u64> = built.iter().skip(1).map(|(sid, _)| sid.0).collect();
    rune_core::sort::sort_u64(&mut built_ids);
    let first_kids = built.first().map_or(&[][..], |(_, n)| n.children());
    let mut new_kids = Vec::with_capacity(first_kids.len() + elem_kids.len());
    new_kids.extend_from_slice(first_kids);
    new_kids.extend(elem_kids);
    let new_sel = built.first().and_then(|(_, n)| n.text_selection().copied());
    let (bounds_changed, kids_changed, sel_changed) = {
        let old = tx.entry(id).expect("checked present above");
        (
            new_bounds.is_some_and(|bounds| old.node.bounds() != bounds),
            old.node.children() != new_kids.as_slice(),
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
        parent_template.set_children(new_kids);
        if sel_changed && let Some(sel) = new_sel {
            parent_template.set_text_selection(sel);
        }
        push_out_delta(out_delta, id, &parent_template);
        let up = tx.upsert(id, parent_template, target_print, old_pass, false);
        changes.structure |= up.structure_changed;
        changes.moved |= up.moved;
    } else {
        tx.set_print(id, target_print);
    }
    for old_k in old_sub_ids {
        if built_ids.binary_search(&old_k.0).is_err() && tx.remove_known(old_k) {
            changes.structure = true;
        }
    }
    for (sub_id, sub_node) in built.into_iter().skip(1) {
        let will_emit = tx.entry(sub_id).is_none_or(|o| o.node != sub_node);
        if will_emit {
            push_out_delta(out_delta, sub_id, &sub_node);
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
                    push_out_delta(&mut out_delta, sc.id, &built);
                    let up = tx.upsert(sc.id, built, sc.target_print, old_pass, false);
                    outcome.changes.structure |= up.structure_changed;
                    outcome.changes.moved |= up.moved;
                } else {
                    tx.set_print(sc.id, sc.target_print);
                }
                if let (Some(sticky_text), Some(template)) = (sc.sticky_text, template) {
                    apply_sticky_text(
                        tx,
                        sc.id,
                        template,
                        None,
                        sc.lbox,
                        sc.target_print,
                        pass,
                        sticky_text,
                        &mut outcome.changes,
                        &mut out_delta,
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
                        push_out_delta(&mut out_delta, st.id, &built);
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
                            st.id,
                            st.node,
                            Some(st.new_bounds),
                            st.lbox,
                            st.target_print,
                            pass,
                            sticky_text,
                            &mut outcome.changes,
                            &mut out_delta,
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
                let to_remove: Vec<AkId> = tx
                    .entry(lf.box_id)
                    .map(|old_box| {
                        old_box
                            .node
                            .children()
                            .iter()
                            .copied()
                            .filter(|old_kid| !new_kids.contains(old_kid))
                            .collect()
                    })
                    .unwrap_or_default();
                for rem_id in to_remove {
                    if tx.remove_known(rem_id) {
                        outcome.changes.structure = true;
                    }
                }
                for (id, built_node) in lf.nodes {
                    let will_emit = tx.entry(id).is_none_or(|old| old.node != built_node);
                    if will_emit {
                        push_out_delta(&mut out_delta, id, &built_node);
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