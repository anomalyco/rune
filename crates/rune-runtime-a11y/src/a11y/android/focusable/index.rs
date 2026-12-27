//! Build and incrementally maintain the TalkBack focus and semantics index directly from the
//! shared canonical [`rune_a11y::A11yTree`] (zero mirror node map, zero node clones).

use std::borrow::Cow;
use std::cmp::Ordering;

use rune_a11y::{A11yTree, Action, Affine, Node, NodeId, Role};
use rune_core::fx::{FxHashMap, FxHashSet};

use super::super::semantics::{
    ActivePane, AndroidNodeSemantics, CollectionContext, custom_actions_for_node,
    derive_collection_info, derive_collection_item, pane_event_class_name, pane_title_for_node,
};
use super::scan::{
    actionable_descendant_words, android_content_description, android_text, fill_filtered_children,
    has_grouping_descendant, has_ungrouped_speaking_descendant, mul_affine, non_blank,
    transform_rect_px,
};
use super::{
    AndroidNodeProps, AndroidTreeIndex, IndexedNode, android_class_name, is_grouping_role,
    is_text_input, resets_grouping_scope,
};
use crate::a11y::roles;

#[cfg(test)]
#[derive(Default)]
pub(super) struct IndexStats {
    pub(super) full_rebuilds: usize,
    pub(super) incremental_updates: usize,
    pub(super) last_visited: usize,
}

#[cfg(not(test))]
#[derive(Default)]
pub(super) struct IndexStats;

#[cfg(test)]
impl IndexStats {
    #[inline(always)] pub(super) fn bump_visited(&mut self) { self.last_visited += 1; }
    #[inline(always)] pub(super) fn reset_visited(&mut self) { self.last_visited = 0; }
    #[inline(always)] pub(super) fn record(&mut self, incremental: bool, visited: &Self) {
        if incremental { self.incremental_updates += 1; } else { self.full_rebuilds += 1; }
        self.last_visited = visited.last_visited;
    }
}

#[cfg(not(test))]
impl IndexStats {
    #[inline(always)] pub(super) fn bump_visited(&mut self) {}
    #[inline(always)] pub(super) fn reset_visited(&mut self) {}
    #[inline(always)] pub(super) fn record(&mut self, _incremental: bool, _visited: &Self) {}
}

#[derive(Clone, Copy)]
pub(super) struct CachedNode {
    pub(super) parent: Option<NodeId>,
    pub(super) parent_transform: Affine,
    pub(super) transform: Affine,
    pub(super) in_group: bool,
    pub(super) is_root: bool,
    pub(super) transparent: bool,
    pub(super) child_in_group: bool,
    pub(super) fresh_child_ordinal: bool,
    pub(super) collection_ctx: Option<CollectionContext>,
    pub(super) child_collection_ctx: Option<CollectionContext>,
    pub(super) ordinal_in: i32,
    pub(super) ordinal_after_self: i32,
    pub(super) ordinal_out: i32,
    pub(super) self_touches_ordinal: bool,
    pub(super) children_touch_ordinal: bool,
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    pub(super) full_preorder: u32,
}

impl CachedNode {
    #[inline]
    pub(super) fn touches_parent_ordinal(self) -> bool {
        self.self_touches_ordinal || (!self.fresh_child_ordinal && self.children_touch_ordinal)
    }
}

#[derive(Clone, Copy)]
pub(super) struct NodeInput {
    pub(super) parent: Option<NodeId>,
    pub(super) parent_transform: Affine,
    pub(super) in_group: bool,
    pub(super) is_root: bool,
    pub(super) collection_ctx: Option<CollectionContext>,
    pub(super) ordinal_in: i32,
}

impl NodeInput {
    #[inline]
    pub(super) fn child(parent: NodeId, c: CachedNode, ordinal_in: i32) -> Self {
        Self {
            parent: Some(parent),
            parent_transform: c.transform,
            in_group: c.child_in_group,
            is_root: false,
            collection_ctx: c.child_collection_ctx,
            ordinal_in,
        }
    }
}

#[derive(Default)]
pub(super) struct IndexScratch {
    pub(super) visited: FxHashSet<u64>,
    pub(super) filtered: Vec<NodeId>,
    pub(super) dirty_recompute: FxHashSet<u64>,
    pub(super) dirty_children: FxHashMap<u64, (usize, usize)>,
    pub(super) children_updated_ids: FxHashSet<u64>,
    pub(super) dirty_transform: Vec<(usize, NodeId)>,
    pub(super) dirty_bounds: Vec<NodeId>,
    pub(super) ordered: Vec<(usize, NodeId)>,
    pub(super) processed: FxHashSet<u64>,
    pub(super) evict_stack: Vec<NodeId>,
    pub(super) path_a: Vec<(u64, usize)>,
    pub(super) path_b: Vec<(u64, usize)>,
    pub(super) label_refs: Vec<NodeId>,
    next_preorder: u32,
    pub(super) stats: IndexStats,
}

impl IndexScratch {
    fn clear(&mut self) {
        self.visited.clear();
        self.filtered.clear();
        self.dirty_recompute.clear();
        self.dirty_children.clear();
        self.children_updated_ids.clear();
        self.dirty_transform.clear();
        self.dirty_bounds.clear();
        self.ordered.clear();
        self.processed.clear();
        self.evict_stack.clear();
        self.label_refs.clear();
        self.next_preorder = 0;
        self.stats.reset_visited();
    }
}

impl AndroidTreeIndex {
    #[doc(hidden)] pub fn ensure_indexed(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let full_dirty = self.full_dirty;
        self.full_dirty = false;
        let Some(shared) = self.shared.clone() else {
            self.clear_index_state();
            return;
        };
        let tree = shared.read();
        if tree.is_empty() {
            self.clear_index_state();
            return;
        }
        let delta = std::mem::take(&mut self.pending_delta);
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        let can_incremental = self.indexed
            && !full_dirty
            && !self.has_shared_edges
            && !delta.full_rebuild
            && self.last_root_id == Some(tree.root_id());
        if can_incremental && self.apply_delta(&tree, &delta, &mut scratch) {
            self.stats.record(true, &scratch.stats);
        } else {
            scratch.clear();
            self.full_rebuild(&tree, &mut scratch);
            self.stats.record(false, &scratch.stats);
        }
        self.scratch = scratch;
        self.pending_delta = delta;
    }

    fn clear_index_state(&mut self) {
        self.indexed = false;
        self.has_shared_edges = false;
        self.last_root_id = None;
        self.last_focus_id = None;
        self.cached.clear();
        self.semantics_by_id.clear();
        self.entries_by_id.clear();
        self.panes_by_id.clear();
        self.labelled_by_fwd.clear();
        self.labelled_by_rev.clear();
        self.pending_panes.clear();
        self.removed_ids.clear();
        self.panes_dirty = false;
        self.panes_changed_since_diff = true;
        self.needs_full_prune = true;
    }

    fn full_rebuild(&mut self, tree: &A11yTree, scratch: &mut IndexScratch) {
        self.clear_index_state();
        let root = tree.root_id();
        self.last_root_id = Some(root);
        self.last_focus_id = Some(tree.focus_id());
        let mut root_ordinal = 0i32;
        let input = NodeInput {
            parent: None,
            parent_transform: Affine::IDENTITY,
            in_group: false,
            is_root: true,
            collection_ctx: None,
            ordinal_in: 0,
        };
        let _ = self.walk_subtree(tree, root, 0, input, &mut root_ordinal, true, scratch);
        self.indexed = true;
    }

    pub(super) fn clear_labelled_by(&mut self, id: NodeId) {
        if self.labelled_by_fwd.is_empty() {
            return;
        }
        if let Some(targets) = self.labelled_by_fwd.remove(&id.0) {
            for t in targets {
                if let Some(refs) = self.labelled_by_rev.get_mut(&t.0) {
                    refs.retain(|&r| r != id);
                    if refs.is_empty() {
                        self.labelled_by_rev.remove(&t.0);
                    }
                }
            }
        }
    }

    fn set_labelled_by(&mut self, id: NodeId, targets: &[NodeId]) {
        if targets.is_empty() && self.labelled_by_fwd.is_empty() {
            return;
        }
        if let Some(existing) = self.labelled_by_fwd.get(&id.0)
            && existing.as_slice() == targets
        {
            return;
        }
        self.clear_labelled_by(id);
        if targets.is_empty() {
            return;
        }
        self.labelled_by_fwd.insert(id.0, targets.to_vec());
        for &t in targets {
            let refs = self.labelled_by_rev.entry(t.0).or_default();
            if !refs.contains(&id) {
                refs.push(id);
            }
        }
    }

    pub(super) fn walk_subtree(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        child_idx: usize,
        input: NodeInput,
        ordinal: &mut i32,
        full: bool,
        scratch: &mut IndexScratch,
    ) -> bool {
        struct Frame<'a> {
            id: NodeId,
            children: &'a [NodeId],
            next_child: usize,
            c: CachedNode,
            any_touch: bool,
            local_ordinal: i32,
        }
        let mut frames: Vec<Frame<'_>> = Vec::new();
        let mut pending = Some((id, child_idx, input));
        loop {
            if let Some((cur_id, cur_idx, cur_input)) = pending.take() {
                let mut enter = true;
                if full {
                    if !scratch.visited.insert(cur_id.0) {
                        self.has_shared_edges = true;
                        enter = false;
                    }
                } else if !scratch.processed.insert(cur_id.0) {
                    return false;
                }
                if enter && let Some(entry) = tree.entry(cur_id) {
                    if let Some(pid) = cur_input.parent
                        && entry.parent() != Some((pid, cur_idx))
                    {
                        if full {
                            self.has_shared_edges = true;
                        } else {
                            return false;
                        }
                    }
                    let node = &entry.node;
                    let is_focused = tree.focus_id() == cur_id;
                    if !cur_input.is_root && !is_focused && node.is_hidden() {
                        if !full && self.cached.contains_key(&cur_id.0) {
                            self.evict_subtree(tree, cur_id, scratch);
                        }
                    } else {
                        let c = self.compute_single_node(tree, cur_id, node, cur_input, full, scratch);
                        let local_ordinal = if c.fresh_child_ordinal { 0 } else { c.ordinal_after_self };
                        self.cached.insert(cur_id.0, c);
                        frames.push(Frame {
                            id: cur_id,
                            children: node.children(),
                            next_child: 0,
                            c,
                            any_touch: false,
                            local_ordinal,
                        });
                    }
                }
            }
            let Some(frame) = frames.last_mut() else {
                return true;
            };
            if frame.next_child > 0 {
                let prev_child = frame.children[frame.next_child - 1];
                if self.cached.get(&prev_child.0).is_some_and(|cc| cc.touches_parent_ordinal()) {
                    frame.any_touch = true;
                }
            }
            if frame.next_child < frame.children.len() {
                let i = frame.next_child;
                frame.next_child = i + 1;
                let child = frame.children[i];
                let c_input = NodeInput {
                    parent: Some(frame.id),
                    parent_transform: frame.c.transform,
                    in_group: frame.c.child_in_group,
                    is_root: false,
                    collection_ctx: frame.c.child_collection_ctx,
                    ordinal_in: frame.local_ordinal,
                };
                pending = Some((child, i, c_input));
                continue;
            }
            let Some(mut done) = frames.pop() else {
                return true;
            };
            done.c.ordinal_out = if done.c.fresh_child_ordinal {
                done.c.ordinal_after_self
            } else {
                done.local_ordinal
            };
            done.c.children_touch_ordinal = done.any_touch;
            self.cached.insert(done.id.0, done.c);
            let out_ord = done.c.ordinal_out;
            if let Some(parent) = frames.last_mut() {
                parent.local_ordinal = out_ord;
            } else {
                *ordinal = out_ord;
            }
        }
    }

    pub(super) fn compute_single_node(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        node: &Node,
        input: NodeInput,
        full: bool,
        scratch: &mut IndexScratch,
    ) -> CachedNode {
        scratch.stats.bump_visited();
        let preorder = if full {
            let p = scratch.next_preorder;
            scratch.next_preorder = p.saturating_add(1);
            p
        } else {
            0
        };
        let transform = match node.transform() {
            Some(local) => mul_affine(input.parent_transform, *local),
            None => input.parent_transform,
        };
        let role = node.role();
        if !input.is_root && matches!(role, Role::GenericContainer | Role::TextRun) {
            if !full {
                if self.semantics_by_id.remove(&id.0).is_some() && self.node_to_vvid.contains_key(&id.0) {
                    self.removed_ids.push(id);
                }
                self.entries_by_id.remove(&id.0);
                if self.panes_by_id.remove(&id.0).is_some() {
                    self.panes_dirty = true;
                }
                self.clear_labelled_by(id);
            }
            return CachedNode {
                parent: input.parent,
                parent_transform: input.parent_transform,
                transform,
                in_group: input.in_group,
                is_root: false,
                transparent: true,
                child_in_group: input.in_group,
                fresh_child_ordinal: false,
                collection_ctx: input.collection_ctx,
                child_collection_ctx: input.collection_ctx,
                ordinal_in: input.ordinal_in,
                ordinal_after_self: input.ordinal_in,
                ordinal_out: input.ordinal_in,
                self_touches_ordinal: false,
                children_touch_ordinal: false,
                full_preorder: preorder,
            };
        }

        let is_focused = tree.focus_id() == id;
        fill_filtered_children(tree, node, &mut scratch.filtered);
        let filtered = scratch.filtered.as_slice();
        let focusable = (node.supports_action(Action::Focus) || (is_focused && !input.is_root))
            && role != Role::ScrollView;
        let clickable = node.supports_action(Action::Click);
        let range_control =
            node.supports_action(Action::Increment) || node.supports_action(Action::Decrement);
        let actionable = focusable || clickable || range_control || is_text_input(role);

        let content_description = android_content_description(tree, node).map(Cow::into_owned);
        let text = android_text(tree, node).map(Cow::into_owned);
        let has_own_spoken = content_description.as_deref().is_some_and(non_blank)
            || text.as_deref().is_some_and(non_blank);

        let props = if input.is_root || role == Role::Window {
            AndroidNodeProps::default()
        } else if is_grouping_role(role) {
            let srf = if actionable {
                false
            } else if filtered.is_empty() {
                has_own_spoken
            } else if has_ungrouped_speaking_descendant(tree, filtered) {
                true
            } else if has_own_spoken && !has_grouping_descendant(tree, filtered) {
                let own = content_description
                    .as_deref()
                    .filter(|s| non_blank(s))
                    .or_else(|| text.as_deref().filter(|s| non_blank(s)))
                    .map(str::trim)
                    .unwrap_or("");
                let child_words = actionable_descendant_words(tree, filtered);
                !own.is_empty() && own != child_words
            } else {
                false
            };
            AndroidNodeProps {
                screen_reader_focusable: srf,
                heading: role == Role::Heading,
            }
        } else if role == Role::Label {
            AndroidNodeProps {
                screen_reader_focusable: !input.in_group && !actionable && has_own_spoken,
                heading: false,
            }
        } else if role == Role::Image {
            AndroidNodeProps {
                screen_reader_focusable: !input.in_group
                    && !actionable
                    && filtered.is_empty()
                    && has_own_spoken,
                heading: false,
            }
        } else {
            AndroidNodeProps::default()
        };

        let custom_actions = custom_actions_for_node(node, &mut self.custom_action_ids);
        let pane_title = pane_title_for_node(node, tree);
        if let Some(ref title) = pane_title {
            let class_name = pane_event_class_name(role);
            if full {
                let pane = ActivePane {
                    title: title.clone(),
                    is_root: input.is_root,
                    class_name,
                };
                self.pending_panes.push((id, pane.clone()));
                self.panes_by_id.insert(id.0, pane);
            } else {
                let unchanged = self.panes_by_id.get(&id.0).is_some_and(|prev| {
                    prev.title == *title
                        && prev.is_root == input.is_root
                        && prev.class_name == class_name
                });
                if !unchanged {
                    self.panes_by_id.insert(
                        id.0,
                        ActivePane {
                            title: title.clone(),
                            is_root: input.is_root,
                            class_name,
                        },
                    );
                    self.panes_dirty = true;
                }
            }
        } else if !full && self.panes_by_id.remove(&id.0).is_some() {
            self.panes_dirty = true;
        }

        let mut ord = input.ordinal_in;
        let (collection, collection_item, child_collection_ctx, fresh_child_ordinal) =
            if let Some((col_info, new_ctx)) = derive_collection_info(
                role,
                node,
                tree,
                Some(tree.focus_id()),
                input.collection_ctx,
            ) {
                (Some(col_info), None, Some(new_ctx), true)
            } else {
                let (item, child_ctx, fresh) = derive_collection_item(
                    role,
                    node,
                    filtered,
                    tree,
                    input.collection_ctx,
                    &mut ord,
                );
                (None, item, child_ctx, fresh)
            };
        let self_touches_ordinal =
            collection.is_none() && (collection_item.is_some() || role == Role::Row);

        self.semantics_by_id.insert(
            id.0,
            AndroidNodeSemantics {
                flags: props.to_flags(),
                collection,
                collection_item,
                pane_title,
                custom_actions,
            },
        );
        let child_count = filtered.len();
        if !input.is_root {
            let class_name = android_class_name(node);
            let bounds_px = node.bounds().map(|r| transform_rect_px(transform, r));
            let android_clickable = clickable || (focusable && !is_focused && !range_control);
            self.entries_by_id.insert(
                id.0,
                IndexedNode {
                    id,
                    class_name,
                    bounds_px,
                    content_description,
                    text,
                    child_count,
                    focusable,
                    clickable: android_clickable,
                    props,
                },
            );
        }
        self.set_labelled_by(id, node.labelled_by());

        let child_in_group = if input.is_root || resets_grouping_scope(role) {
            false
        } else if is_grouping_role(role) || roles::leaf_control(role) {
            true
        } else {
            input.in_group
        };

        CachedNode {
            parent: input.parent,
            parent_transform: input.parent_transform,
            transform,
            in_group: input.in_group,
            is_root: input.is_root,
            transparent: false,
            child_in_group,
            fresh_child_ordinal,
            collection_ctx: input.collection_ctx,
            child_collection_ctx,
            ordinal_in: input.ordinal_in,
            ordinal_after_self: ord,
            ordinal_out: ord,
            self_touches_ordinal,
            children_touch_ordinal: false,
            full_preorder: preorder,
        }
    }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    pub(super) fn cmp_node_order(
        &self,
        tree: Option<&A11yTree>,
        a: NodeId,
        b: NodeId,
        path_a: &mut Vec<(u64, usize)>,
        path_b: &mut Vec<(u64, usize)>,
    ) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        if self.has_shared_edges {
            let pa = self.cached.get(&a.0).map_or(u32::MAX, |c| c.full_preorder);
            let pb = self.cached.get(&b.0).map_or(u32::MAX, |c| c.full_preorder);
            return pa.cmp(&pb).then_with(|| a.0.cmp(&b.0));
        }
        if let Some(tree) = tree {
            cmp_preorder(tree, a, b, path_a, path_b)
        } else {
            a.0.cmp(&b.0)
        }
    }
}


pub(super) fn cmp_preorder(
    tree: &A11yTree,
    a: NodeId,
    b: NodeId,
    path_a: &mut Vec<(u64, usize)>,
    path_b: &mut Vec<(u64, usize)>,
) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let root = tree.root_id();
    let cap = tree.node_count();
    let fill = |mut cur: NodeId, out: &mut Vec<(u64, usize)>| {
        out.clear();
        let mut steps = 0usize;
        while cur != root && steps <= cap {
            let Some((pid, idx)) = tree.entry(cur).and_then(|e| e.parent()) else {
                break;
            };
            out.push((cur.0, idx));
            cur = pid;
            steps += 1;
        }
    };
    fill(a, path_a);
    fill(b, path_b);
    let mut ia = path_a.len();
    let mut ib = path_b.len();
    while ia > 0 && ib > 0 {
        ia -= 1;
        ib -= 1;
        let (na, idx_a) = path_a[ia];
        let (nb, idx_b) = path_b[ib];
        if na != nb {
            return idx_a.cmp(&idx_b).then_with(|| na.cmp(&nb));
        }
    }
    path_a.len().cmp(&path_b.len()).then_with(|| a.0.cmp(&b.0))
}
