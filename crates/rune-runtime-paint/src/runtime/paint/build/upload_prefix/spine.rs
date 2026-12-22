//! Leading upload-prefix spine certification over the base instance stream.
//!
//! Walks the leading paint spine inside `[0..walk_limit)`, descending through balanced in-place
//! `SELF_LAYER` containers and committing only at `layer_depth == 0` so `[0..prefix_len)` stays
//! balanced.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

/// Maximum pre-child box instances compared on an open ancestor container along the root-to-dirty
/// spine (matching `certify.rs`).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

/// Maximum nested balanced in-place `SELF_LAYER` containers descended along the prefix spine.
const MAX_SPINE_SELF_LAYERS: usize = 16;

#[derive(Clone, Copy)]
struct OpenSelfLayer {
    node: usize,
    opened_layers: usize,
    now_end_inst: usize,
    was_end_inst: usize,
}

impl OpenSelfLayer {
    const EMPTY: Self = Self {
        node: 0,
        opened_layers: 0,
        now_end_inst: 0,
        was_end_inst: 0,
    };
}

#[inline]
fn try_close_open_self_layer(
    live: &[Instance],
    prev: &[Instance],
    ol: OpenSelfLayer,
    frontier: usize,
    walk_limit: usize,
) -> Option<(usize, u64)> {
    if ol.now_end_inst != ol.was_end_inst
        || ol.now_end_inst > walk_limit
        || frontier != ol.now_end_inst.saturating_sub(ol.opened_layers)
    {
        return None;
    }
    let (cur_close, prev_close) = (
        live.get(frontier..ol.now_end_inst)?,
        prev.get(frontier..ol.now_end_inst)?,
    );
    if !crate::render::upload::same(cur_close, prev_close) {
        return None;
    }
    Some((ol.now_end_inst, ol.opened_layers as u64))
}

impl PaintBuildUploadPrefixSpineCoreExt for RuntimeCore {
    /// Walks the leading paint spine inside `[0..walk_limit)` over base-stream buffer `live`,
    /// descending through balanced in-place `SELF_LAYER` containers via [`Self::self_layer_descent_ok`]
    /// and committing only at `layer_depth == 0` so `[0..prefix_len)` stays balanced.
    fn certify_prefix_spine(
        &self,
        n: usize,
        tree_order: bool,
        walk_limit: usize,
        live: &[Instance],
    ) -> (usize, u64, bool) {
        let k = self.paint.keep.or_init();
        let is_lifted_root = |idx: usize| -> bool {
            self.tree.node(idx).vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };

        let (mut frontier, mut proof_compared, mut pending_has_layers) = (0usize, 0u64, false);
        let (mut depth0_frontier, mut depth0_has_layers) = (0usize, false);
        let mut open_layers = [OpenSelfLayer::EMPTY; MAX_SPINE_SELF_LAYERS];
        let mut open_depth = 0usize;
        let mut cur = self.first_paint_child(tree_order, None, n);
        let mut verified_parent: Option<usize> = None;
        let mut steps = 0usize;

        while let Some(i) = cur {
            if steps >= n || frontier >= walk_limit {
                break;
            }
            steps += 1;
            if (self.tree.has_above && self.tree.node(i).above.is_some())
                || (k.has_lifted && is_lifted_root(i))
            {
                break;
            }
            let o_raw = k.old[i];
            if o_raw == NONE {
                break;
            }
            let o = o_raw as usize;
            let (Some(&was), Some(&was_shift)) = (k.prev.get(o), k.prev_shift.get(o)) else {
                break;
            };
            let (now, now_shift) = (k.recs[i], k.shift[i]);
            if now.capture_slot() != 0
                || was.capture_slot() != 0
                || now.inst_start as usize != frontier
                || was.inst_start as usize != frontier
            {
                break;
            }
            if let Some(p) = self.tree.node(i).parent()
                && verified_parent != Some(p)
            {
                let po = k.old[p];
                if po == NONE || !certify::exported_inh_exact_eq(self, p, po as usize) {
                    break;
                }
                verified_parent = Some(p);
            }
            if now.subtree_len == 0 || (now.subtree_len as usize) > n || was.subtree_len == 0 || (was.subtree_len as usize) > k.prev.len() {
                break;
            }

            if self.subtree_is_unshifted_keep_copy(i, o_raw, walk_limit) {
                if (now_shift.flags & shift::HAS_LAYER) != 0 {
                    pending_has_layers = true;
                }
                frontier = now.inst_end(&k.rec_extras) as usize;
                if open_depth == 0 {
                    depth0_frontier = frontier;
                    depth0_has_layers |= pending_has_layers;
                }
                cur = {
                    let mut u = i;
                    loop {
                        let parent = if tree_order || self.tree.is_present(u) || self.tree.parent_of(u).is_some_and(|p| self.tree.is_exiting(p)) {
                            self.tree.parent_of(u)
                        } else {
                            None
                        };
                        if let Some(sib) = self.next_paint_sibling(tree_order, u, parent, n) {
                            break Some(sib);
                        }
                        let Some(parent) = parent else {
                            break None;
                        };
                        if open_depth > 0 && open_layers[open_depth - 1].node == parent {
                            let ol = open_layers[open_depth - 1];
                            let Some((nf, cmp)) = try_close_open_self_layer(
                                live,
                                &k.instances,
                                ol,
                                frontier,
                                walk_limit,
                            ) else {
                                break None;
                            };
                            frontier = nf;
                            proof_compared += cmp;
                            open_depth -= 1;
                            if open_depth == 0 {
                                depth0_frontier = frontier;
                                depth0_has_layers |= pending_has_layers;
                            }
                        } else {
                            let po = k.old[parent];
                            if po == NONE
                                || k.recs[parent].inst_end(&k.rec_extras) as usize != frontier
                                || k.prev
                                    .get(po as usize)
                                    .is_none_or(|pr| pr.inst_end(&k.prev_rec_extras) as usize != frontier)
                            {
                                break None;
                            }
                        }
                        u = parent;
                    }
                };
                continue;
            }

            let Some(fc) = self.first_paint_child(tree_order, Some(i), n) else {
                break;
            };
            if k.has_lifted && is_lifted_root(fc) {
                break;
            }
            let co_raw = k.old[fc];
            if co_raw == NONE {
                break;
            }
            let co = co_raw as usize;
            let Some(&was_child) = k.prev.get(co) else {
                break;
            };
            if was_child.parent_slot != o as u32
                || k.recs[fc].subtree_len == 0
                || k.recs[fc].capture_slot() != 0
                || was_child.capture_slot() != 0
                || !certify::exported_inh_exact_eq(self, i, o)
            {
                break;
            }
            let (child_inst0, was_child_inst0) =
                (k.recs[fc].inst_start as usize, was_child.inst_start as usize);
            if child_inst0 != was_child_inst0 || child_inst0 < frontier || child_inst0 > walk_limit
            {
                break;
            }
            let now_self_layer = (now_shift.flags & shift::SELF_LAYER) != 0;
            let was_self_layer = (was_shift.flags & shift::SELF_LAYER) != 0;
            if now_self_layer || was_self_layer {
                if !now_self_layer
                    || !was_self_layer
                    || open_depth >= MAX_SPINE_SELF_LAYERS
                    || now.inst_end(&k.rec_extras) != was.inst_end(&k.prev_rec_extras)
                    || (now.inst_end(&k.rec_extras) as usize) > walk_limit
                {
                    break;
                }
                let Some((opened_layers, cmp)) = self.self_layer_descent_ok(i, o, fc, tree_order)
                else {
                    break;
                };
                open_layers[open_depth] = OpenSelfLayer {
                    node: i,
                    opened_layers,
                    now_end_inst: now.inst_end(&k.rec_extras) as usize,
                    was_end_inst: was.inst_end(&k.prev_rec_extras) as usize,
                };
                open_depth += 1;
                proof_compared += cmp;
                pending_has_layers = true;
                verified_parent = Some(i);
                frontier = child_inst0;
                cur = Some(fc);
                continue;
            }
            let own_len = child_inst0 - frontier;
            if own_len > MAX_ANCESTOR_BOX_INSTANCES {
                break;
            }
            if own_len > 0 {
                let (Some(cur_own), Some(prev_own)) = (
                    live.get(frontier..child_inst0),
                    k.instances.get(frontier..child_inst0),
                ) else {
                    break;
                };
                if certify::has_layer_or_effect_inst(cur_own)
                    || certify::has_layer_or_effect_inst(prev_own)
                {
                    break;
                }
                proof_compared += own_len as u64;
                if !crate::render::upload::same(cur_own, prev_own) {
                    break;
                }
            }
            verified_parent = Some(i);
            frontier = child_inst0;
            if open_depth == 0 {
                depth0_frontier = frontier;
                depth0_has_layers |= pending_has_layers;
            }
            cur = Some(fc);
        }

        (depth0_frontier, proof_compared, depth0_has_layers)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildUploadPrefixSpineCoreExt {
    fn certify_prefix_spine(&self, n: usize, tree_order: bool, walk_limit: usize, live: &[Instance]) -> (usize, u64, bool);
}
