//! Scrollport text-layout walking and clean-slot skipping for `LayoutBoundary` remounts.

use std::cell::RefCell;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use super::*;

#[inline(always)]
pub(super) fn bit_get(bits: &[u64], slot: usize) -> bool {
    bits.get(slot >> 6).is_some_and(|&w| (w & (1u64 << (slot & 63))) != 0)
}

#[inline(always)]
pub(super) fn bit_set(bits: &mut [u64], slot: usize) {
    if let Some(w) = bits.get_mut(slot >> 6) {
        *w |= 1u64 << (slot & 63);
    }
}

#[inline(always)]
pub(super) fn first_present_child_slot(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    cur: usize,
) -> Option<usize> {
    let mut c = topo.get(cur)?.first_child;
    while c != types::TOPO_NONE {
        let s = c as usize;
        if !nodes[s].geom_flags.is_exiting() {
            return Some(s);
        }
        c = topo[s].next_sibling;
    }
    None
}

#[inline(always)]
fn next_skip_within_present(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root: usize,
    mut cur: usize,
) -> Option<usize> {
    while cur != root {
        let mut sib = topo[cur].next_sibling;
        while sib != types::TOPO_NONE {
            let s = sib as usize;
            if !nodes[s].geom_flags.is_exiting() {
                return Some(s);
            }
            sib = topo[s].next_sibling;
        }
        cur = nodes[cur].parent().filter(|&p| p != cur)?;
    }
    None
}

#[inline(always)]
pub(super) fn next_preorder_within_present(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root: usize,
    cur: usize,
) -> Option<usize> {
    first_present_child_slot(nodes, topo, cur)
        .or_else(|| next_skip_within_present(nodes, topo, root, cur))
}

#[derive(Default)]
pub(super) struct RemountSolveScratch {
    pub(super) inserted: Vec<u64>,
    pub(super) updated: Vec<u64>,
    pub(super) dirty: Vec<u64>,
    pub(super) skip_node_undo: Vec<u64>,
    pub(super) clean_text: Vec<u64>,
    pub(super) origin_changed: Vec<u64>,
}

impl ScratchBuf for RemountSolveScratch {
    #[inline]
    fn clear(&mut self) {
        self.inserted.clear();
        self.updated.clear();
        self.dirty.clear();
        self.skip_node_undo.clear();
        self.clean_text.clear();
        self.origin_changed.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.inserted, 64);
        shrink_clear(&mut self.updated, 64);
        shrink_clear(&mut self.dirty, 64);
        shrink_clear(&mut self.skip_node_undo, 64);
        shrink_clear(&mut self.clean_text, 64);
        shrink_clear(&mut self.origin_changed, 64);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.inserted, 8);
        shrink_clear(&mut self.updated, 8);
        shrink_clear(&mut self.dirty, 8);
        shrink_clear(&mut self.skip_node_undo, 8);
        shrink_clear(&mut self.clean_text, 8);
        shrink_clear(&mut self.origin_changed, 8);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.inserted)
            .saturating_add(vec_cap_bytes(&self.updated))
            .saturating_add(vec_cap_bytes(&self.dirty))
            .saturating_add(vec_cap_bytes(&self.skip_node_undo))
            .saturating_add(vec_cap_bytes(&self.clean_text))
            .saturating_add(vec_cap_bytes(&self.origin_changed))
    }
}

rune_core::tls::thread_local! {
    static REMOUNT_SOLVE_SCRATCH: RefCell<ScratchSlot<RemountSolveScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_remount_solve_scratch() { rest_slot(&REMOUNT_SOLVE_SCRATCH); }
fn trim_remount_solve_scratch() { trim_slot(&REMOUNT_SOLVE_SCRATCH); }

#[inline]
pub(super) fn take_remount_solve_scratch() -> ScratchGuard<RemountSolveScratch> {
    take_slot(&REMOUNT_SOLVE_SCRATCH, rest_remount_solve_scratch, trim_remount_solve_scratch)
}

pub(super) fn populate_solve_bitsets(
    scratch: &mut RemountSolveScratch,
    slot_cap: usize,
    delta: &types::CommitDelta,
    undo: &types::CommitUndo,
) {
    let words = slot_cap.div_ceil(64);
    scratch.inserted.resize(words, 0);
    scratch.updated.resize(words, 0);
    scratch.dirty.resize(words, 0);
    scratch.skip_node_undo.resize(words, 0);
    scratch.clean_text.resize(words, 0);
    scratch.origin_changed.resize(words, 0);
    for &s in delta.inserted.iter().chain(&delta.unparked).chain(&undo.inserted) {
        bit_set(&mut scratch.inserted, s);
        bit_set(&mut scratch.dirty, s);
        bit_set(&mut scratch.skip_node_undo, s);
    }
    for &s in &delta.updated {
        bit_set(&mut scratch.updated, s);
        bit_set(&mut scratch.dirty, s);
    }
    for (s, _) in &undo.updated_nodes {
        bit_set(&mut scratch.updated, *s);
        bit_set(&mut scratch.dirty, *s);
        bit_set(&mut scratch.skip_node_undo, *s);
    }
    for &(s, _) in &undo.exiting_changed {
        bit_set(&mut scratch.dirty, s);
    }
}



/// Whether an untouched staying node `n` (whose `local.w`, `local.h`, and `inset` were already
/// matched bit-for-bit to its pre-commit geometry inside `place_interior_subtree`, with
/// `!needs_inline_placement` on both `n` and its parent) is guaranteed to keep its existing text
/// layout without relayout. Returns `Some(true)` for a clean text node, `Some(false)` for a
/// non-text node, and `None` when the node must be visited.
#[inline]
#[doc(hidden)] pub fn remount_node_text_clean_in_span(
    n: &Node,
    geom: types::NodeGeom<'_>,
    text_epoch: u64,
    scale_bits: u32,
) -> Option<bool> {
    let Some(tn) = n.cold.text_ref() else {
        return Some(false);
    };
    let spec = &tn.spec;
    let layout_ok = tn.layout.as_ref().map_or(n.layout_released(), |l| {
        !matches!(l, crate::text::TextLayout::Paragraphs(p) if p.waiting())
    });
    let clean = !n.deferred_offscreen()
        && !n.has_table_overflow()
        && layout_ok
        && tn.epoch == text_epoch
        && !n.is_secure()
        && !n.in_secure()
        && n.input.is_none()
        && !spec.redacted
        && spec.cold.live.is_none()
        && spec.cold.advance_in.is_none()
        && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
        && geom.w(n) > 0.0;
    clean.then_some(true)
}

fn record_inline_subtree_undo(
    tree: &types::TreeState,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
    parent_idx: usize,
) {
    if !undo.saved_valid {
        return;
    }
    let saved_len = undo.saved_slot_len;
    for d in tree.walk_present_from(parent_idx).skip(1) {
        if d < saved_len {
            tree.record_node_mutation(d, undo, Some(delta));
            let id = tree.node(d).id;
            undo.record_override(id, tree.local_overrides.get(&id).copied());
            if let Some(&orig) = tree.root_origins.get(d) {
                undo.record_origin(d, orig);
            }
        }
    }
}

impl Measurement<'_> {
    fn place_remount_inline_children(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        parent_idx: usize,
        scale: f32,
        bump_epochs: bool,
    ) {
        self.tree.ensure_origins();
        record_inline_subtree_undo(&*self.tree, &mut self.undo, &mut self.delta, parent_idx);
        let (tree, departing) = (&mut *self.tree, &mut *self.departing_glides);
        let tl = tree.split_layout_mut();
        inline::place_inline_children_with_glides(
            taffy,
            text,
            tl.nodes,
            tl.topo,
            tl.tables,
            tl.local_overrides,
            tl.root_origins,
            parent_idx,
            scale,
            departing,
        );
        if bump_epochs {
            inline::bump_inline_descendant_epochs(tl.nodes, tl.topo, parent_idx);
        }
    }

    /// Walks `scroll_idx`'s present descendants in pre-order, skipping slots marked clean in
    /// `clean_text_bits` while `text.text_epoch()` stays at `start_text_epoch`, and visiting only
    /// newly mounted or dirty text nodes.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn layout_remount_scrollport_text(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        clean_text_bits: &[u64],
        inserted_bits: &[u64],
        scroll_idx: usize,
        start_text_epoch: u64,
        scale: f32,
        any_kept: &mut bool,
    ) -> usize {
        let mut text_visited = 0usize;
        let mut cur = first_present_child_slot(self.tree.slots_slice(), self.tree.topo(), scroll_idx);
        while let Some(i) = cur {
            let next = next_preorder_within_present(
                self.tree.slots_slice(),
                self.tree.topo(),
                scroll_idx,
                i,
            );
            if text.text_epoch() == start_text_epoch && bit_get(clean_text_bits, i) {
                cur = next;
                continue;
            }
            if self.layout_remount_text_at(taffy, text, Some(inserted_bits), i, scale, any_kept) {
                text_visited += 1;
            }
            cur = next;
        }
        text_visited
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn layout_remount_text_at(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        inserted_bits: Option<&[u64]>,
        i: usize,
        scale: f32,
        any_kept: &mut bool,
    ) -> bool {
        let is_newly_inserted = inserted_bits.is_some_and(|bits| bit_get(bits, i));
        let (
            w,
            prev_text_epoch,
            has_inline,
            is_live,
            kept_valid,
            reflow_relaid,
            had_waiting,
            has_live_text_seen,
            was_reused,
        ) = {
            let tree = &*self.tree;
            let n = tree.node(i);
            let Some(spec) = n.text_spec() else {
                return false;
            };
            let cur_g = self.curr_geom(taffy);
            let ins = cur_g.inset(n);
            let nw = cur_g.w(n);
            let detached_inline = nw == 0.0
                || n.parent().is_some_and(|p| {
                    tree.is_present(p)
                        && tree
                            .node(p)
                            .text_spec()
                            .is_some_and(text_layout::needs_inline_placement)
                });
            let raw_w = if detached_inline {
                taffy.box_layout(n.taffy).w
            } else {
                debug_assert_eq!(nw.to_bits(), taffy.box_layout(n.taffy).w.to_bits());
                nw
            };
            let w = (raw_w - ins[0] - ins[2]).max(0.0);
            let prev_text_epoch = n.text_epoch();
            let epoch_stale = prev_text_epoch != text.text_epoch();
            let reused_old = if is_newly_inserted {
                None
            } else {
                let candidate = self
                    .undo
                    .updated_nodes
                    .iter()
                    .find(|(s, _)| *s == i)
                    .map(|(_, old)| old)
                    .unwrap_or(n);
                (!candidate.geom_flags.is_exiting()).then_some(candidate)
            };
            let has_inline = text_layout::needs_inline_placement(spec);
            let is_live = spec.cold.live.is_some();
            let reflow = reused_old.and_then(|old| {
                self.reflow_widths
                    .filter(|m| !m.is_empty())
                    .and_then(|m| m.get(&old.id).copied())
            });
            let old_g = self.prev_geom(taffy);
            let kept_valid = reused_old.is_some_and(|old| {
                if old.geom_flags.has_local_override()
                    && self.undo.overrides.iter().any(|&(id, _)| id == old.id)
                {
                    return false;
                }
                if is_live {
                    text_layout::can_keep_live_text_layout(n, spec, old, old_g, w, epoch_stale, reflow)
                } else {
                    text_layout::can_keep_reused_text_layout(
                        n, spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                    )
                }
            });
            let had_waiting = matches!(
                n.text_layout(),
                Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting()
            );
            let has_live_text_seen = n.cold.get().is_some_and(|c| c.live_text_seen.is_some());
            (
                w,
                prev_text_epoch,
                has_inline,
                is_live,
                kept_valid,
                reflow.is_some(),
                had_waiting,
                has_live_text_seen,
                reused_old.is_some(),
            )
        };
        if kept_valid {
            *any_kept = true;
            if has_inline {
                self.place_remount_inline_children(taffy, text, i, scale, false);
            }
            return true;
        }
        if !is_newly_inserted {
            self.tree.record_node_mutation(i, &mut self.undo, Some(&mut self.delta));
        }
        let mut epoch_bumped = false;
        if is_live {
            if has_live_text_seen {
                let (node, tables, overrides, exiting, _, origins) = self.tree.split_node_mut(i);
                let cur_g = types::NodeGeom::curr(taffy, overrides, exiting, &[], origins);
                relayout::lay_out_live_text(text, node, tables, cur_g, w, scale);
                node.epoch = crate::runtime::paint::state::next_epoch();
                if has_inline {
                    self.place_remount_inline_children(taffy, text, i, scale, reflow_relaid);
                }
                return true;
            }
            if was_reused {
                self.tree.node_mut(i).epoch = crate::runtime::paint::state::next_epoch();
                epoch_bumped = true;
            }
        } else {
            let node = self.tree.node_mut(i);
            crate::runtime::motion::tracks::record_departing_glide(self.departing_glides, node);
            text_layout::release_non_paragraph_layout(node);
        }
        {
            let (node, tables, overrides, exiting, _, origins) = self.tree.split_node_mut(i);
            let cur_g = types::NodeGeom::curr(taffy, overrides, exiting, &[], origins);
            relayout::lay_out_text(text, node, tables, cur_g, w, scale);
            if !epoch_bumped && (reflow_relaid || had_waiting || node.text_epoch() != prev_text_epoch) {
                node.epoch = crate::runtime::paint::state::next_epoch();
            }
        }
        if has_inline {
            self.place_remount_inline_children(taffy, text, i, scale, reflow_relaid);
        }
        true
    }
}
