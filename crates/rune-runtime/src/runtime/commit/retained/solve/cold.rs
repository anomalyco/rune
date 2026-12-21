//! Outlined cold retained-subtree bailout, fallback, and index-resync helpers for [`super`].

#![forbid(unsafe_code)]

use super::*;

pub(super) struct ExteriorTextCtx<'a> {
    pub(super) plans: &'a [SplicePlan],
    pub(super) reused: &'a [memo_reuse::ReusedSpan],
    pub(super) scan: &'a UntouchedScan,
}

#[cold]
#[inline(never)]
pub(super) fn mark_plans_dirty_to_root(
    taffy: &mut LayoutEngine, nodes: &[Node], plans: &[SplicePlan], all_plans: bool,
) {
    for plan in plans {
        if all_plans || plan.dirty {
            let idx = plan.new_idx;
            taffy.mark_dirty_and_ancestors(
                nodes[idx].taffy,
                std::iter::successors(nodes[idx].parent(), |&p| nodes[p].parent())
                    .map(|p| nodes[p].taffy),
            );
        }
    }
}

fn resolve_id(n: &mut Node, path_ids: &mut HashMap<types::NodePath, NodeId>, next_id: &mut u64) -> NodeId {
    if n.id != NodeId(0) {
        debug_assert_eq!(path_ids.get(n.path.as_str()).copied(), Some(n.id));
        n.id
    } else {
        let id = intern_id(n.path.as_str(), path_ids, next_id);
        n.id = id;
        id
    }
}

fn index_range(
    node_index: &mut NodeIndex, path_ids: &mut HashMap<types::NodePath, NodeId>,
    next_id: &mut u64, slice: &mut [Node], start: usize,
) {
    for (offset, n) in slice.iter_mut().enumerate() {
        node_index.insert(resolve_id(n, path_ids, next_id), start + offset);
    }
}

impl Measurement<'_> {
    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    pub(super) fn assert_spliced_container_geom(&self, taffy: &LayoutEngine, nodes: &[Node], plans: &[SplicePlan]) {
        let (old_g, cur_g) = (self.prev_geom(taffy), self.curr_geom(taffy));
        for plan in plans {
            let (old, cur) = (&self.nodes[plan.old_idx], &nodes[plan.new_idx]);
            let (ol, cl) = (old_g.local(self.nodes, plan.old_idx), cur_g.local(nodes, plan.new_idx));
            debug_assert_eq!(
                [cl.x.to_bits(), cl.y.to_bits(), cl.w.to_bits(), cl.h.to_bits()],
                [ol.x.to_bits(), ol.y.to_bits(), ol.w.to_bits(), ol.h.to_bits()],
                "spliced container local must remain preserved",
            );
            debug_assert_eq!(
                cur_g.target(nodes, plan.new_idx).map(f32::to_bits),
                old_g.target(self.nodes, plan.old_idx).map(f32::to_bits),
                "spliced container target must remain preserved",
            );
            debug_assert!(
                types::inset_bits_eq(cur_g.inset(cur), old_g.inset(old)),
                "spliced container inset must remain preserved",
            );
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn relayout_exterior_text(
        &mut self, text: &mut TextSystem, taffy: &mut LayoutEngine, nodes: &mut [Node], ctx: ExteriorTextCtx<'_>,
    ) -> bool {
        let scale = self.env.scale;
        let (plans, reused, scan) = (ctx.plans, ctx.reused, ctx.scan);
        let mut bumped_reused_epoch = false;
        let mut span_idx = 0usize;
        for &new_idx in &scan.relayout_text {
            while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= new_idx {
                span_idx += 1;
            }
            let reflow = self
                .reflow_widths
                .filter(|m| !m.is_empty())
                .and_then(|m| m.get(&nodes[new_idx].id).copied());
            let reused_old = reused
                .get(span_idx)
                .filter(|s| s.same_path && new_idx >= s.new_start && new_idx < s.new_start + s.len)
                .and_then(|s| self.nodes.get(s.old_start + (new_idx - s.new_start)));
            let keep = reused_old.and_then(|old| {
                let spec = nodes[new_idx].text_spec()?;
                if nodes[new_idx].input.is_none() || spec.cold.live.is_some() { return None; }
                let (old_g, cur_g) = (self.prev_geom(taffy), self.curr_geom(taffy));
                let ins = cur_g.inset(&nodes[new_idx]);
                let w = (taffy.box_layout(nodes[new_idx].taffy).w - ins[0] - ins[2]).max(0.0);
                let epoch_stale = nodes[new_idx].text_epoch() != text.text_epoch();
                text_layout::can_keep_reused_text_layout(
                    &nodes[new_idx], spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                )
                .then(|| text_layout::needs_inline_placement(spec))
            });
            if let Some(has_inline) = keep {
                if has_inline {
                    inline::place_inline_children_with_glides(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, new_idx, scale, self.departing_glides);
                }
                continue;
            }
            bumped_reused_epoch |= layout_spliced_node_text(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, self.departing_glides, new_idx, true, reflow.is_some(), scale);
        }
        if let Some(rw) = self.reflow_widths.filter(|m| !m.is_empty()) {
            for (&id, r) in rw {
                if let Some(&i) = self.node_index.get(&id)
                    && (r.live || r.width != self.curr_geom(taffy).w(&nodes[i]))
                    && !plans.iter().any(|p| i > p.new_idx && i < p.new_subtree_end)
                    && !scan.relayout_text.contains(&i)
                {
                    bumped_reused_epoch |= layout_spliced_node_text(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, self.departing_glides, i, true, true, scale);
                }
            }
        }
        bumped_reused_epoch
    }

    #[cold]
    #[inline(never)]
    pub(super) fn resync_node_index(&mut self, nodes: &mut [Node], plans: &[SplicePlan]) {
        let (node_index, old_nodes, path_ids, next_id) =
            (&mut *self.node_index, &*self.nodes, &mut *self.path_ids, &mut *self.next_id);
        if node_index.is_synced_len(old_nodes.len())
            && node_index.fits_len(nodes.len())
            && plans.first().is_some_and(|p| p.old_idx == p.new_idx)
        {
            for plan in plans {
                for old in &old_nodes[(plan.old_idx + 1)..plan.subtree_end] {
                    node_index.remove(&old.id);
                }
            }
            let mut cur_new = plans[0].new_idx;
            let mut shifted = false;
            for plan in plans {
                if shifted {
                    index_range(node_index, path_ids, next_id, &mut nodes[cur_new..plan.new_idx], cur_new);
                    let id = resolve_id(&mut nodes[plan.new_idx], path_ids, next_id);
                    node_index.insert(id, plan.new_idx);
                } else {
                    debug_assert_eq!(plan.new_idx, plan.old_idx);
                    debug_assert_eq!(nodes[plan.new_idx].id, old_nodes[plan.old_idx].id);
                }
                let body_start = plan.new_idx + 1;
                index_range(node_index, path_ids, next_id, &mut nodes[body_start..plan.new_subtree_end], body_start);
                cur_new = plan.new_subtree_end;
                shifted = plan.new_subtree_end != plan.subtree_end;
            }
            if shifted {
                index_range(node_index, path_ids, next_id, &mut nodes[cur_new..], cur_new);
            }
            #[cfg(debug_assertions)]
            {
                for (i, n) in nodes.iter().enumerate() {
                    debug_assert!(
                        n.id != NodeId(0) && node_index.get(&n.id).copied() == Some(i),
                        "incremental node_index mismatch at node {i} (id={:?})",
                        n.id,
                    );
                }
                debug_assert_eq!(node_index.len(), nodes.len(), "incremental node_index len mismatch");
            }
            return;
        }
        node_index.rebuild(nodes.len());
        index_range(node_index, path_ids, next_id, nodes, 0);
    }
}

fn collect_external_dep_keys<'a>(
    external_dep_nodes: impl IntoIterator<Item = usize>,
    nodes: &'a [Node],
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
        let Some(rare) = nodes[ni].cold.get().and_then(|c| c.rare.get()) else {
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
fn any_node_matches_dep_keys(
    slice: &[Node],
    small: &[&str],
    large: Option<&HashSet<&str>>,
) -> bool {
    if small.is_empty() && large.is_none() {
        return false;
    }
    slice.iter().any(|n| {
        let Some(k) = n.key.as_deref() else {
            return false;
        };
        match large {
            Some(set) => set.contains(k),
            None => small.iter().any(|&s| s == k),
        }
    })
}

#[cold]
#[inline(never)]
pub(super) fn external_deps_touch_range(
    external_dep_nodes: impl IntoIterator<Item = usize>, nodes: &[Node], range: std::ops::Range<usize>,
) -> bool {
    let mut small = [""; 8];
    let (small_len, large) = collect_external_dep_keys(external_dep_nodes, nodes, &mut small);
    any_node_matches_dep_keys(&nodes[range], &small[..small_len], large.as_ref())
}

#[cold]
#[inline(never)]
pub(super) fn external_deps_touch_plans(
    external_dep_nodes: &[usize], old_nodes: &[Node], nodes: &[Node], plans: &[SplicePlan],
) -> bool {
    let mut small = [""; 8];
    let (small_len, large) =
        collect_external_dep_keys(external_dep_nodes.iter().copied(), nodes, &mut small);
    let small = &small[..small_len];
    let large = large.as_ref();
    if small.is_empty() && large.is_none() {
        return false;
    }
    plans.iter().any(|plan| {
        any_node_matches_dep_keys(&old_nodes[(plan.old_idx + 1)..plan.subtree_end], small, large)
            || any_node_matches_dep_keys(
                &nodes[(plan.new_idx + 1)..plan.new_subtree_end],
                small,
                large,
            )
    })
}
