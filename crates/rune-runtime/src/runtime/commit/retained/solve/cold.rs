//! Outlined cold retained-subtree bailout, fallback, and external-dependency helpers for
//! [`super`].

#![forbid(unsafe_code)]

use super::*;

pub(super) struct ExteriorTextCtx<'a> {
    pub(super) plans: &'a [SplicePlan],
    pub(super) scan: &'a UntouchedScan,
}

#[cold]
#[inline(never)]
pub(super) fn mark_plans_dirty_to_root(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    plans: &[SplicePlan],
    all_plans: bool,
) {
    for plan in plans {
        if all_plans || plan.dirty {
            let slot = plan.container_slot;
            let n = tree.node(slot);
            taffy.mark_dirty_and_ancestors(
                n.taffy,
                std::iter::successors(n.parent(), |&p| tree.parent_of(p))
                    .map(|p| tree.node(p).taffy),
            );
        }
    }
}

/// Calls [`inline::place_inline_children_with_glides`] (and optionally
/// [`inline::bump_inline_descendant_epochs`]) after snapshotting affected present descendants into
/// `undo` so `OldTreeView` and rollback stay byte-exact.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn place_inline_children_with_undo(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    inline_undo_ids: &mut Vec<(usize, NodeId, Option<MRect>)>,
    parent_idx: usize,
    bump_epochs: bool,
    scale: f32,
) {
    tree.ensure_origins();
    let record = undo.saved_valid;
    let saved_len = undo.saved_slot_len;
    inline_undo_ids.clear();
    if record {
        let mut cur = inline::next_present_in_subtree(
            tree.slots_slice(),
            tree.topo(),
            parent_idx,
            parent_idx,
            true,
        );
        while let Some(d) = cur {
            if d < saved_len {
                undo.record_updated_node(d, tree.node(d).clone());
                if d < tree.root_origins.len() {
                    undo.record_origin(d, tree.root_origins[d]);
                }
            }
            let id = tree.node(d).id;
            inline_undo_ids.push((d, id, tree.local_overrides.get(&id).copied()));
            cur = inline::next_present_in_subtree(
                tree.slots_slice(),
                tree.topo(),
                parent_idx,
                d,
                true,
            );
        }
    }
    {
        let types::TreeLayoutMut { nodes, topo, tables, local_overrides, root_origins, .. } =
            tree.split_layout_mut();
        inline::place_inline_children_with_glides(
            taffy,
            text,
            nodes,
            topo,
            tables,
            local_overrides,
            root_origins,
            parent_idx,
            scale,
            departing_glides,
        );
        if bump_epochs {
            inline::bump_inline_descendant_epochs(nodes, topo, parent_idx);
        }
    }
    if record {
        for &(_, id, prev) in inline_undo_ids.iter() {
            let now = tree.local_overrides.get(&id).copied();
            let same = match (prev, now) {
                (None, None) => true,
                (Some(a), Some(b)) => types::rect_bits_eq(a, b),
                _ => false,
            };
            if !same {
                undo.record_override(id, prev);
            }
        }
    }
}

impl Measurement<'_> {
    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    pub(super) fn assert_spliced_container_geom(
        &self,
        taffy: &LayoutEngine,
        plans: &[SplicePlan],
    ) {
        let cur_g = self.curr_geom(taffy);
        let tree: &types::TreeState = &self.tree;
        for plan in plans {
            let cur = tree.node(plan.container_slot);
            let (ol, cl) = (plan.old_local, cur_g.local_tree(tree, plan.container_slot));
            debug_assert_eq!(
                [cl.x.to_bits(), cl.y.to_bits(), cl.w.to_bits(), cl.h.to_bits()],
                [ol.x.to_bits(), ol.y.to_bits(), ol.w.to_bits(), ol.h.to_bits()],
                "spliced container local must remain preserved",
            );
            debug_assert_eq!(
                cur_g.target_tree(tree, plan.container_slot).map(f32::to_bits),
                plan.old_target.map(f32::to_bits),
                "spliced container target must remain preserved",
            );
            debug_assert!(
                types::inset_bits_eq(cur_g.inset(cur), plan.old_inset),
                "spliced container inset must remain preserved",
            );
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn relayout_exterior_text(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        ctx: ExteriorTextCtx<'_>,
        old_scratch: &mut types::OldTreeScratch,
        inline_undo_ids: &mut Vec<(usize, NodeId, Option<MRect>)>,
    ) -> bool {
        let scale = self.env.scale;
        let rw = self.reflow_widths.filter(|m| !m.is_empty());
        let (plans, scan) = (ctx.plans, ctx.scan);
        let mut bumped_reused_epoch = false;
        for &slot in &scan.relayout_text {
            if !self.tree.is_present(slot) {
                continue;
            }
            let cur_text_epoch = text.text_epoch();
            let (keep, has_reflow) = {
                let tree: &types::TreeState = &self.tree;
                let n = tree.node(slot);
                let reflow = rw.and_then(|m| m.get(&n.id).copied());
                let old_view = tree.old_tree_view(old_scratch, &self.undo);
                let keep = old_view.old_node(slot).and_then(|old| {
                    let spec = n.text_spec()?;
                    if n.input.is_none() || spec.cold.live.is_some() {
                        return None;
                    }
                    if !self.undo.overrides.is_empty() && old.geom_flags.has_local_override() {
                        return None;
                    }
                    let old_g = self.prev_geom(&*taffy);
                    let cur_g = self.curr_geom(&*taffy);
                    let ins = cur_g.inset(n);
                    let w = (taffy.box_layout(n.taffy).w - ins[0] - ins[2]).max(0.0);
                    let epoch_stale = n.text_epoch() != cur_text_epoch;
                    text_layout::can_keep_reused_text_layout(
                        n, spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                    )
                    .then(|| text_layout::needs_inline_placement(spec))
                });
                (keep, reflow.is_some())
            };
            if let Some(has_inline) = keep {
                if has_inline {
                    place_inline_children_with_undo(
                        taffy,
                        text,
                        &mut self.tree,
                        &mut self.undo,
                        self.departing_glides,
                        inline_undo_ids,
                        slot,
                        false,
                        scale,
                    );
                    refresh_old_scratch(
                        old_scratch,
                        self.tree.slot_cap(),
                        &self.undo,
                        &self.delta.inserted,
                    );
                }
                continue;
            }
            let (bumped, placed_inline) = layout_spliced_node_text(
                taffy,
                text,
                &mut self.tree,
                &mut self.undo,
                &mut self.delta,
                self.departing_glides,
                inline_undo_ids,
                slot,
                true,
                has_reflow,
                scale,
            );
            if placed_inline {
                refresh_old_scratch(
                    old_scratch,
                    self.tree.slot_cap(),
                    &self.undo,
                    &self.delta.inserted,
                );
            }
            bumped_reused_epoch |= bumped;
        }
        if let Some(rw) = rw {
            for (&id, r) in rw {
                let target_slot = {
                    let tree: &types::TreeState = &self.tree;
                    tree.node_index.get(&id).copied().filter(|&i| {
                        tree.is_present(i)
                            && (r.live || r.width != self.curr_geom(&*taffy).w(tree.node(i)))
                            && !plans.iter().any(|p| {
                                i != p.container_slot && tree.contains_descendant(p.container_slot, i)
                            })
                            && !scan.relayout_text.contains(&i)
                    })
                };
                if let Some(i) = target_slot {
                    let (bumped, placed_inline) = layout_spliced_node_text(
                        taffy,
                        text,
                        &mut self.tree,
                        &mut self.undo,
                        &mut self.delta,
                        self.departing_glides,
                        inline_undo_ids,
                        i,
                        true,
                        true,
                        scale,
                    );
                    if placed_inline {
                        refresh_old_scratch(
                            old_scratch,
                            self.tree.slot_cap(),
                            &self.undo,
                            &self.delta.inserted,
                        );
                    }
                    bumped_reused_epoch |= bumped;
                }
            }
        }
        bumped_reused_epoch
    }
}

fn collect_external_dep_keys<'a>(
    external_dep_nodes: impl IntoIterator<Item = usize>,
    tree: &'a types::TreeState,
    small: &mut [&'a str; 8],
) -> (usize, Option<HashSet<&'a str>>) {
    let mut small_len = 0usize;
    let mut large: Option<HashSet<&'a str>> = None;
    let mut push_key = |k: &'a str| {
        if let Some(set) = large.as_mut() {
            set.insert(k);
        } else if !small[..small_len].contains(&k) {
            if small_len < small.len() {
                small[small_len] = k;
                small_len += 1;
            } else {
                let mut set =
                    HashSet::with_capacity_and_hasher(small.len() * 2, Default::default());
                for &prev in &*small {
                    set.insert(prev);
                }
                set.insert(k);
                large = Some(set);
            }
        }
    };
    for ni in external_dep_nodes {
        let Some(n) = tree.get_node(ni) else {
            continue;
        };
        let Some(rare) = n.cold.get().and_then(|c| c.rare.get()) else {
            continue;
        };
        if let Some(a) = rare.above.as_ref() {
            // `Anchor::key` uses `""` as the no-key sentinel (`anchor_index_in`), whereas
            // `above_boundary` and `span_y_of` are `Option`s and match `Some("")` literally.
            if a.rect.is_none() && !a.key.is_empty() {
                push_key(a.key.as_str());
            }
            if let Some(b) = rare.above_boundary.as_deref() {
                push_key(b);
            }
        }
        if let Some(s) = rare.span_y_of.as_deref() {
            push_key(s);
        }
    }
    (small_len, large)
}

#[inline]
fn node_matches_dep_keys(n: &Node, small: &[&str], large: Option<&HashSet<&str>>) -> bool {
    let Some(k) = n.key.as_deref() else {
        return false;
    };
    match large {
        Some(set) => set.contains(k),
        None => small.iter().any(|&s| s == k),
    }
}

#[cold]
#[inline(never)]
pub(super) fn external_deps_touch_plans(
    external_dep_nodes: &[usize],
    tree: &types::TreeState,
    old_view: types::OldTreeView<'_>,
    plans: &[SplicePlan],
) -> bool {
    let mut small = [""; 8];
    let (small_len, large) =
        collect_external_dep_keys(external_dep_nodes.iter().copied(), tree, &mut small);
    let small = &small[..small_len];
    let large = large.as_ref();
    if small.is_empty() && large.is_none() {
        return false;
    }
    plans.iter().any(|plan| {
        plan.old_interior
            .iter()
            .copied()
            .filter_map(|s| old_view.old_node(s))
            .any(|n| node_matches_dep_keys(n, small, large))
            || tree
                .walk_present_from(plan.container_slot)
                .skip(1)
                .any(|s| node_matches_dep_keys(tree.node(s), small, large))
    })
}
