//! Reusable per-commit scratch buffers for `apply` and `prune_exited`, plus fast clearing of the
//! previous commit's `Node` buffer without walking `moved` memo spans.
use super::*;

#[inline]
#[doc(hidden)] pub fn take_cleared<T>(v: &mut Vec<T>) -> Vec<T> {
    let mut out = std::mem::take(v);
    out.clear();
    out
}

/// True when a brand-new `Mount::Initial` node carries no transform, blur, scale, rotation,
/// group-opacity, live binding, loop, border-bottom, icon-turn, transition-motion override, or
/// streaming text reveal, so `apply` can mount it directly via `Scene::insert_resting_child`
/// without probing per-channel tracks.
#[inline]
#[doc(hidden)] pub fn is_plain_resting_mount(n: &Node) -> bool {
    let cold_ok = n.cold.get().is_none_or(|c| {
        c.static_scale == 1.0
            && c.rare.get().is_none_or(|r| {
                r.transition_motion.is_none()
                    && r.transition_opacity_motion.is_none()
                    && r.looping.is_none()
                    && r.live.is_empty()
            })
    });
    if !cold_ok {
        return false;
    }
    let vis_ok = n.vis.cold.get().is_none_or(|vc| {
        vc.group_opacity.is_none()
            && vc.rare.get().is_none_or(|vr| {
                vr.offset == [0.0; 2]
                    && vr.rotate == 0.0
                    && vr.rotate_y == 0.0
                    && vr.rotate_x == 0.0
                    && vr.blur == 0.0
                    && vr.border_bottom.is_none()
                    && vr.border_linear.is_none()
                    && vr.icon_turn == 0.0
                    && vr.enter_delay == 0.0
            })
    });
    vis_ok && n.text().is_none_or(|t| t.reveal < 0.0)
}

/// Resolves `parent_idx`'s `Scene` slot from the preorder `stack`, falling back to one
/// `Scene::slot_of` lookup (and caching it on `stack`) when `parent_idx` was skipped.
#[inline]
#[doc(hidden)] pub fn resolve_parent_slot(
    stack: &mut Vec<(usize, u32)>,
    nodes: &[Node],
    scene: &Scene,
    parent_idx: Option<usize>,
) -> Option<u32> {
    let Some(p) = parent_idx else {
        stack.clear();
        return None;
    };
    while stack.last().is_some_and(|&(idx, _)| idx > p) {
        stack.pop();
    }
    if let Some(&(_, slot)) = stack.last().filter(|&&(idx, _)| idx == p) {
        return Some(slot);
    }
    let slot = scene.slot_of(nodes[p].id)?;
    stack.push((p, slot));
    Some(slot)
}

/// Pushes `(i, slot)` onto `stack` only when the next preorder node is a direct child of `i`.
#[inline]
#[doc(hidden)] pub fn push_parent_slot_if_needed(
    stack: &mut Vec<(usize, u32)>,
    nodes: &[Node],
    i: usize,
    slot: u32,
) {
    if nodes.get(i + 1).and_then(Node::parent) == Some(i) {
        while stack.last().is_some_and(|&(idx, _)| idx >= i) {
            stack.pop();
        }
        stack.push((i, slot));
    }
}

/// Fast-path mount of a brand-new resting node in `apply`, clearing any stale transition-motion
/// override, resolving its parent slot from `parent_slots`, inserting lazily via
/// `Scene::insert_lazy_resting`, and recording its slot if its next preorder sibling is a child.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn mount_resting_child(
    scene: &mut Scene,
    parent_slots: &mut Vec<(usize, u32)>,
    nodes: &[Node],
    i: usize,
    scene_rect: MRect,
    fit_ride: f32,
    rides_y: &[bool],
) {
    let n = &nodes[i];
    let id = n.id;
    scene.clear_transition_motion(id);
    scene.clear_transition_opacity_motion(id);
    let parent_idx = n.parent();
    let parent_id = parent_idx.map(|p| nodes[p].id);
    let pslot = resolve_parent_slot(parent_slots, nodes, scene, parent_idx);
    let rv = if fit_ride != 0.0 && rides_y.get(i).copied().unwrap_or(false) { fit_ride } else { 0.0 };
    let tr = n.cold.get().and_then(|c| c.transition.as_deref().copied());
    let slot = scene.insert_lazy_resting(
        id,
        parent_id,
        pslot,
        scene_rect,
        n.vis.opacity,
        Corners(n.vis.radii()),
        rune_motion::Color::TRANSPARENT,
        tr,
        n.vis_flags.ride_trailing(),
        rv,
    );
    push_parent_slot_if_needed(parent_slots, nodes, i, slot);
}

/// Identity of a text layout released by `release_kept_layouts` before measuring, so `apply`
/// can preserve paint epochs for rebuilt text nodes that kept the exact same cached layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReleasedLayoutId {
    Single {
        id: Option<std::num::NonZeroU64>,
        addr: usize,
    },
    Paragraphs(std::num::NonZeroU64),
}

#[derive(Default)]
#[doc(hidden)] pub struct ApplyScratch {
    #[doc(hidden)] pub culled: Vec<bool>,
    #[doc(hidden)] pub concealed: Vec<bool>,
    #[doc(hidden)] pub rows: Vec<usize>,
    #[doc(hidden)] pub new_ids: Vec<NodeId>,
    #[doc(hidden)] pub new_set: HashSet<NodeId>,
    #[doc(hidden)] pub order: Vec<NodeId>,
    #[doc(hidden)] pub order_seen: HashSet<NodeId>,
    #[doc(hidden)] pub resolved_margins: Vec<(f32, f32)>,
    #[doc(hidden)] pub live_by_id: HashMap<NodeId, row_reorder::LiveRow>,
    #[doc(hidden)] pub exit_parents: HashSet<NodeId>,
    #[doc(hidden)] pub opened: Vec<NodeId>,
    #[doc(hidden)] pub shut: Vec<NodeId>,
    #[doc(hidden)] pub reopened: Vec<(usize, bool, bool)>,
    #[doc(hidden)] pub held_folds: Vec<(NodeId, f32)>,
    #[doc(hidden)] pub time_scales: Vec<f32>,
    #[doc(hidden)] pub arrivals: Vec<(Rc<str>, usize, bool)>,
    #[doc(hidden)] pub mounted: Vec<bool>,
    /// Per node: inside an `El::mount_whole` subtree on its mounting (or reviving) commit.
    #[doc(hidden)] pub whole_mounted: Vec<bool>,
    #[doc(hidden)] pub slid: Vec<bool>,
    #[doc(hidden)] pub top_moved: Vec<f32>,
    #[doc(hidden)] pub rides_y: Vec<bool>,
    #[doc(hidden)] pub parent_dh: Vec<f32>,
    /// Per node: held at its landing width this commit (`El::hold_landing_width`).
    #[doc(hidden)] pub held: Vec<bool>,
    /// Per parent node: unkeyed direct child counts in the previous and current commits.
    /// Kept zeroed between commits by resetting only `unkeyed_touched` indices.
    #[doc(hidden)] pub old_unkeyed: Vec<u32>,
    #[doc(hidden)] pub new_unkeyed: Vec<u32>,
    /// Parent indices touched during the current `check_unkeyed_shifts` call.
    #[doc(hidden)] pub unkeyed_touched: Vec<usize>,
    /// Per node: reused unkeyed `Position::Absolute` sibling whose frame must snap this commit.
    #[doc(hidden)] pub unkeyed_snap: Vec<bool>,
    #[doc(hidden)] pub old_ids: Vec<NodeId>,
    #[doc(hidden)] pub moved_spans: Vec<(usize, usize)>,
    #[doc(hidden)] pub remap: Vec<Option<usize>>,
    /// Sparse `(old_idx, id, layout)` entries emitted in ascending `old_idx` order by
    /// `release_kept_layouts` so `apply` checks rebuilt text without sizing an `old.len()` vector.
    #[doc(hidden)] pub released_layouts: Vec<(usize, NodeId, ReleasedLayoutId)>,
    /// Whether the currently committed `tree.nodes` contains any revealed secure field or
    /// redacted text, gating `apply`'s conceal-detection scan. Retained across `rest()`.
    #[doc(hidden)] pub has_revealed: bool,
    /// Shared lazily-built index of `self.tree.nodes` (`old_nodes`) across `apply` passes.
    #[doc(hidden)] pub old_finder: paint_tracks::Finder,
    /// Reusable buffer for removed nodes needing `hover_pruned` notification; always cleared
    /// before `apply` returns so no old `Node`s or references are retained between commits.
    #[doc(hidden)] pub pruned: Vec<Node>,
    /// Reusable per-node `drew_nothing` flags for `apply` and `retire_removed_nodes`.
    #[doc(hidden)] pub drew_nothing: Vec<bool>,
    /// Reusable set of previously unseen `NodeId`s for virtual-list re-entry.
    #[doc(hidden)] pub unseen_ids: HashSet<NodeId>,
    /// Reusable preorder stack of `(node_idx, scene_slot)` for O(1) parent-slot resolution in `apply`.
    #[doc(hidden)] pub parent_slots: Vec<(usize, u32)>,
    /// What `unseen_before_and_after` works in.
    #[doc(hidden)] pub unseen: crate::runtime::motion::unseen_presence::UnseenScratch,
    /// Sparse feature indices of the previously committed present tree, reused across memo spans.
    #[doc(hidden)] pub prev_summary: super::apply::scan::TreeScanSummary,
    /// Reusable buffer for building the incoming commit's sparse feature indices.
    #[doc(hidden)] pub next_summary: super::apply::scan::TreeScanSummary,
    /// Node IDs mounted or re-entered in a non-`Present` phase, pruned in O(|entering|) before
    /// `clean_apply_spans` so reused nodes avoid per-node `scene.phase` map probes.
    #[doc(hidden)] pub entering_ids: HashSet<NodeId>,
    /// Structural snapshot of the last `update_layer_paint_order` pass.
    #[doc(hidden)] pub layer_order_guard: super::apply::scan::LayerOrderGuard,
    /// `Scene::mutation_gen()` observed at the end of the previous `apply`, guarding
    /// `assume_old_present` against external mutations through `Runtime::scene`.
    #[doc(hidden)] pub last_apply_scene_gen: Option<u64>,
    /// `(nodes_gen, presence_gen)` proving `0..present_len` stayed in `Scene` across motion ticks.
    #[doc(hidden)] pub prefix_present_scene_gen: Option<(u64, u64)>,
    /// Commit-registered virtual-list ownership per enclosing scroll viewport (`scroll_path`).
    #[doc(hidden)] pub virtual_scroll_owners: HashMap<NodeId, VirtualScrollOwner>,
    /// Reusable per-commit map of removed node -> next surviving sibling for `plan_exit_slots`.
    #[doc(hidden)] pub exit_live_slots: HashMap<NodeId, NodeId>,
    /// Double-buffer swap map for `finish_exit_slots` so `TreeState::exit_slots` retains capacity.
    #[doc(hidden)] pub exit_slots_prev: HashMap<NodeId, NodeId>,
    /// Reusable `(old_parent_idx, new_parent_idx)` list for `plan_exit_slots`.
    #[doc(hidden)] pub exit_slot_parents: Vec<(usize, usize)>,
    /// Reusable non-default sibling rank slots for single-parent `plan_exit_slots`.
    #[doc(hidden)] pub exit_next_ranked: Vec<((i16, u8), NodeId)>,
    /// Reusable `old_parent_idx -> new_parent_idx` map for multi-parent `plan_exit_slots`.
    #[doc(hidden)] pub exit_parent_map: HashMap<usize, usize>,
    /// Reusable `(old_parent_idx, rank) -> next_live_id` map for multi-parent `plan_exit_slots`.
    #[doc(hidden)] pub exit_next_by_parent: HashMap<(usize, (i16, u8)), NodeId>,
    #[doc(hidden)] pub departing_glides: crate::runtime::motion::tracks::DepartingGlides,
}

/// Registered virtual-list ownership for a scroll viewport (`scroll_path`), populated at commit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum VirtualScrollOwner {
    /// Exactly one live non-nested `virtual_rows` / `virtualize` child list is directly owned by
    /// this nearest enclosing viewport.
    Single {
        list_id: NodeId,
        list_path: types::NodePath,
    },
    /// Multiple direct virtual lists, a nested virtual list sharing this viewport, or a
    /// `virtual_items` container sit beneath this scroll viewport (fail-closed against `PoseOnly`).
    Invalid,
}

impl CommitState {
    /// Returns the commit-registered virtual-list owner entry for scroll viewport `scroll_id`.
    #[inline]
    #[doc(hidden)] pub fn virtual_scroll_owner(
        &self,
        scroll_id: NodeId,
    ) -> Option<&VirtualScrollOwner> {
        self.apply_scratch.virtual_scroll_owners.get(&scroll_id)
    }

    #[inline]
    #[doc(hidden)] pub fn summary_ready_for_apply(
        &self,
        nodes_gen: u64,
        present_len: usize,
        total_len: usize,
        nodes_ptr: usize,
    ) -> bool {
        self.apply_scratch.prev_summary.is_ready_for_apply(nodes_gen, present_len, total_len, nodes_ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn advance_summary_gen(&mut self, nodes_gen: u64, ready_for_apply: bool) {
        self.apply_scratch.prev_summary.advance_gen(nodes_gen, ready_for_apply);
    }

    #[inline]
    #[doc(hidden)] pub fn prev_summary_inputs(&self) -> &[usize] {
        &self.apply_scratch.prev_summary.flags.inputs
    }

    #[inline]
    #[doc(hidden)] pub fn prev_summary_return_to(&self) -> &[usize] {
        &self.apply_scratch.prev_summary.flags.return_to
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn has_revealed(&self) -> bool {
        self.apply_scratch.has_revealed
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_has_revealed(&mut self, revealed: bool) {
        self.apply_scratch.has_revealed = revealed;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn unseen_sweep_runs(&self) -> u64 {
        self.apply_scratch.unseen.sweep_runs
    }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn unseen_visited_nodes(&self) -> u64 { self.apply_scratch.unseen.visited_nodes }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn old_finder_map_builds(&self) -> usize { self.apply_scratch.old_finder.map_builds() }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn old_finder_indexed_nodes(&self) -> u64 { self.apply_scratch.old_finder.indexed_nodes() }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn unseen_last_old_at(&self, i: usize) -> Option<usize> { self.apply_scratch.unseen.olds.get(i).copied().flatten() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn prev_summary_matches(
        &self,
        nodes_gen: u64,
        present_len: usize,
        total_len: usize,
        nodes_ptr: usize,
    ) -> bool {
        self.apply_scratch
            .prev_summary
            .matches(nodes_gen, present_len, total_len, nodes_ptr)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn mount_whole_buffer_caps(&self) -> (usize, usize, usize, usize, usize, usize) {
        let p = &self.apply_scratch.prev_summary.mount_whole;
        let n = &self.apply_scratch.next_summary.mount_whole;
        let w = &self.apply_scratch.whole_mounted;
        (p.capacity(), p.as_ptr() as usize, n.capacity(), n.as_ptr() as usize, w.capacity(), w.as_ptr() as usize)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn probe_steady_mount_whole(&self, nodes: &[Node], scene: &Scene, allocs: fn() -> usize) -> (bool, usize) {
        let mut out = Vec::new();
        let before = allocs();
        mark_mounting_whole_subtrees(
            nodes,
            &self.apply_scratch.prev_summary.mount_whole,
            &self.apply_scratch.prev_summary.flags.portal_roots,
            self.apply_scratch.prev_summary.flags.has_non_preorder(),
            scene,
            &mut out,
        );
        (out.is_empty() && out.capacity() == 0, allocs() - before)
    }
}

impl ApplyScratch {
    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::{shrink_clear, shrink_set};
        shrink_clear(&mut self.culled, 64);
        shrink_clear(&mut self.concealed, 64);
        shrink_clear(&mut self.rows, 64);
        shrink_clear(&mut self.new_ids, 64);
        self.new_set.clear();
        shrink_set(&mut self.new_set, 64);
        shrink_clear(&mut self.order, 64);
        self.order_seen.clear();
        shrink_set(&mut self.order_seen, 64);
        shrink_clear(&mut self.resolved_margins, 64);
        self.live_by_id.clear();
        crate::runtime::rest::shrink_map(&mut self.live_by_id, 64);
        self.exit_parents.clear();
        shrink_set(&mut self.exit_parents, 64);
        shrink_clear(&mut self.opened, 64);
        shrink_clear(&mut self.shut, 64);
        shrink_clear(&mut self.reopened, 64);
        shrink_clear(&mut self.held_folds, 64);
        shrink_clear(&mut self.time_scales, 64);
        shrink_clear(&mut self.arrivals, 64);
        shrink_clear(&mut self.mounted, 64);
        shrink_clear(&mut self.whole_mounted, 64);
        shrink_clear(&mut self.slid, 64);
        shrink_clear(&mut self.top_moved, 64);
        shrink_clear(&mut self.rides_y, 64);
        shrink_clear(&mut self.parent_dh, 64);
        shrink_clear(&mut self.held, 64);
        shrink_clear(&mut self.old_unkeyed, 64);
        shrink_clear(&mut self.new_unkeyed, 64);
        shrink_clear(&mut self.unkeyed_touched, 64);
        shrink_clear(&mut self.unkeyed_snap, 64);
        shrink_clear(&mut self.old_ids, 64);
        shrink_clear(&mut self.moved_spans, 64);
        shrink_clear(&mut self.remap, 64);
        shrink_clear(&mut self.released_layouts, 64);
        self.old_finder.rest();
        shrink_clear(&mut self.pruned, 16);
        shrink_clear(&mut self.drew_nothing, 64);
        self.unseen_ids.clear();
        shrink_set(&mut self.unseen_ids, 64);
        shrink_clear(&mut self.parent_slots, 64);
        self.unseen.rest();
        self.prev_summary.rest();
        self.next_summary.rest_clear();
        shrink_set(&mut self.entering_ids, 16);
        crate::runtime::rest::shrink_map(&mut self.virtual_scroll_owners, 16);
        self.exit_live_slots.clear(); crate::runtime::rest::shrink_map(&mut self.exit_live_slots, 16);
        self.exit_slots_prev.clear(); crate::runtime::rest::shrink_map(&mut self.exit_slots_prev, 16);
        shrink_clear(&mut self.exit_slot_parents, 16);
        shrink_clear(&mut self.exit_next_ranked, 16);
        self.exit_parent_map.clear(); crate::runtime::rest::shrink_map(&mut self.exit_parent_map, 16);
        self.exit_next_by_parent.clear(); crate::runtime::rest::shrink_map(&mut self.exit_next_by_parent, 16);
        self.departing_glides.clear(); crate::runtime::rest::shrink_map(&mut self.departing_glides, 16);
    }

    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.culled.capacity() * size_of::<bool>()
            + self.concealed.capacity() * size_of::<bool>()
            + self.rows.capacity() * size_of::<usize>()
            + self.new_ids.capacity() * size_of::<NodeId>()
            + self.new_set.capacity() * size_of::<NodeId>()
            + self.order.capacity() * size_of::<NodeId>()
            + self.order_seen.capacity() * size_of::<NodeId>()
            + self.resolved_margins.capacity() * size_of::<(f32, f32)>()
            + self.live_by_id.capacity() * (size_of::<(NodeId, row_reorder::LiveRow)>() + 1)
            + self.exit_parents.capacity() * (size_of::<NodeId>() + 1)
            + self.opened.capacity() * size_of::<NodeId>()
            + self.shut.capacity() * size_of::<NodeId>()
            + self.reopened.capacity() * size_of::<(usize, bool, bool)>()
            + self.held_folds.capacity() * size_of::<(NodeId, f32)>()
            + self.time_scales.capacity() * size_of::<f32>()
            + self.arrivals.capacity() * size_of::<(Rc<str>, usize, bool)>()
            + self.mounted.capacity() * size_of::<bool>()
            + self.whole_mounted.capacity() * size_of::<bool>()
            + self.slid.capacity() * size_of::<bool>()
            + self.top_moved.capacity() * size_of::<f32>()
            + self.rides_y.capacity() * size_of::<bool>()
            + self.parent_dh.capacity() * size_of::<f32>()
            + self.held.capacity() * size_of::<bool>()
            + self.old_unkeyed.capacity() * size_of::<u32>()
            + self.new_unkeyed.capacity() * size_of::<u32>()
            + self.unkeyed_touched.capacity() * size_of::<usize>()
            + self.unkeyed_snap.capacity() * size_of::<bool>()
            + self.old_ids.capacity() * size_of::<NodeId>()
            + self.moved_spans.capacity() * size_of::<(usize, usize)>()
            + self.remap.capacity() * size_of::<Option<usize>>()
            + self.released_layouts.capacity() * size_of::<(usize, NodeId, ReleasedLayoutId)>()
            + self.pruned.capacity() * size_of::<Node>()
            + self.drew_nothing.capacity() * size_of::<bool>()
            + self.unseen_ids.capacity() * (size_of::<NodeId>() + 1)
            + self.parent_slots.capacity() * size_of::<(usize, u32)>()
            + self.entering_ids.capacity() * size_of::<NodeId>()
            + self.virtual_scroll_owners.capacity()
                * (size_of::<(NodeId, VirtualScrollOwner)>() + 1)
            + self.exit_live_slots.capacity() * (size_of::<(NodeId, NodeId)>() + 1)
            + self.exit_slots_prev.capacity() * (size_of::<(NodeId, NodeId)>() + 1)
            + self.exit_slot_parents.capacity() * size_of::<(usize, usize)>()
            + self.exit_next_ranked.capacity() * size_of::<((i16, u8), NodeId)>()
            + self.exit_parent_map.capacity() * (size_of::<(usize, usize)>() + 1)
            + self.exit_next_by_parent.capacity() * (size_of::<((usize, (i16, u8)), NodeId)>() + 1)
            + self.departing_glides.capacity() * (size_of::<(NodeId, crate::runtime::motion::tracks::DepartingGlide)>() + 1)
            + self.prev_summary.estimated_bytes()
            + self.next_summary.estimated_bytes()
    }
}

impl RuntimeCore {
    /// Rebuilds the commit-time `scroll_path -> VirtualScrollOwner` registry for all live
    /// `virtual_rows` / `virtualize` lists and `virtual_items` containers in `0..present_len`.
    #[doc(hidden)] pub fn sync_virtual_scroll_owners(&mut self, present_len: usize) {
        self.commit.apply_scratch.virtual_scroll_owners.clear();
        if self.commit.virtuals.is_empty() && self.commit.virtual_items.is_empty() {
            return;
        }
        let nodes = &self.tree.nodes[..present_len.min(self.tree.nodes.len())];
        let owners = &mut self.commit.apply_scratch.virtual_scroll_owners;
        for (list_path, v) in &self.commit.virtuals {
            let Some(&list_id) = self.tree.path_ids.get(list_path.as_str()) else {
                continue;
            };
            let Some(&li) = self.tree.node_index.get(&list_id) else {
                continue;
            };
            let Some(ln) = nodes.get(li) else {
                continue;
            };
            if ln.id != list_id || ln.hidden() || !ln.virtual_list() {
                continue;
            }
            let resolved_scroll = self.tree.path_ids.get(v.scroll_path.as_str()).copied();
            let mut saw_resolved_ancestor = false;
            let mut cur = Some(li);
            while let Some(idx) = cur {
                if nodes[idx].scroll.is_some() {
                    let sid = nodes[idx].id;
                    if Some(sid) == resolved_scroll && idx != li && !v.nested {
                        saw_resolved_ancestor = true;
                        match owners.entry(sid) {
                            std::collections::hash_map::Entry::Vacant(e) => {
                                let path = if !ln.path.is_empty() {
                                    ln.path.clone()
                                } else {
                                    types::NodePath::from(list_path.as_str())
                                };
                                e.insert(VirtualScrollOwner::Single {
                                    list_id,
                                    list_path: path,
                                });
                            }
                            std::collections::hash_map::Entry::Occupied(mut e) => {
                                *e.get_mut() = VirtualScrollOwner::Invalid;
                            }
                        }
                        break;
                    }
                    owners.insert(sid, VirtualScrollOwner::Invalid);
                    if idx != li && Some(sid) == resolved_scroll {
                        saw_resolved_ancestor = true;
                        break;
                    }
                }
                cur = nodes[idx].parent();
            }
            if let Some(sid) = resolved_scroll
                && !saw_resolved_ancestor
            {
                owners.insert(sid, VirtualScrollOwner::Invalid);
            }
        }
        for item_path in self.commit.virtual_items.keys() {
            let Some(&ii) = self
                .tree
                .path_ids
                .get(item_path.as_str())
                .and_then(|id| self.tree.node_index.get(id))
            else {
                continue;
            };
            if ii >= nodes.len() || nodes[ii].hidden() {
                continue;
            }
            let mut cur = Some(ii);
            while let Some(idx) = cur {
                if nodes[idx].scroll.is_some() {
                    owners.insert(nodes[idx].id, VirtualScrollOwner::Invalid);
                }
                cur = nodes[idx].parent();
            }
        }
    }
}

/// Drops the un-moved `Node`s in `old_nodes` and returns the empty `Vec<Node>` allocation for the
/// next commit's `flatten`, skipping `moved` memo spans whose placeholders own nothing.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn clear_old_nodes(
    mut old_nodes: Vec<Node>,
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
) -> Vec<Node> {
    let len = old_nodes.len();
    if len == 0 {
        return old_nodes;
    }
    spans_scratch.clear();
    spans_scratch.extend(reused.iter().filter(|s| s.moved && s.len > 0).map(|s| (s.old_start, s.len)));
    if spans_scratch.is_empty() {
        old_nodes.clear();
        return old_nodes;
    }
    if !spans_scratch.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0) {
        rune_core::sort::small_sort_unstable_by(spans_scratch, |a, b| a.0 < b.0);
    }
    let ptr = old_nodes.as_mut_ptr();
    // SAFETY: `0..len` was initialized; every slot inside a `moved` span holds a `Node::moved_stub`
    // with zero heap allocations or reference counts (asserted in debug builds), and every slot
    // outside those spans is dropped once via `drop_in_place` after `set_len(0)` prevents unwinds
    // from double-dropping.
    unsafe {
        old_nodes.set_len(0);
        let mut cur = 0usize;
        for &(start, slen) in spans_scratch.iter() {
            let s = start.min(len);
            while cur < s {
                std::ptr::drop_in_place(ptr.add(cur));
                cur += 1;
            }
            let end = (start + slen).min(len);
            #[cfg(debug_assertions)]
            for k in s..end {
                let stub = &*ptr.add(k);
                debug_assert!(
                    stub.is_moved_stub()
                        && stub.path.is_empty()
                        && stub.path.ptr_addr().is_none()
                        && stub.key.is_none()
                        && stub.text().is_none()
                        && stub.text_layout().is_none()
                        && stub.input.is_none()
                        && stub.focus.is_empty()
                        && stub.handlers.is_empty()
                        && stub.cold.is_empty()
                        && stub.vis.cold.is_empty()
                );
            }
            if end > cur {
                cur = end;
            }
        }
        while cur < len {
            std::ptr::drop_in_place(ptr.add(cur));
            cur += 1;
        }
    }
    old_nodes
}

/// True when `nodes[i]` has an immediately preceding in-flow sibling whose `prop::FRAME` is
/// actively animating under matching reflow motion at a shared vertical edge, so `apply` must take
/// the full mount path and call `scan::join_reflow_edge` instead of the resting fast path.
#[inline]
#[doc(hidden)] pub fn precedes_reflowing_sibling(
    nodes: &[Node], geom: types::NodeGeom<'_>,
    i: usize,
    scene: &Scene,
) -> bool {
    let row = &nodes[i];
    let Some(parent) = row.parent() else {
        return false;
    };
    if i == parent + 1 || row.frame_motion.is_none() {
        return false;
    }
    let mut j = i - 1;
    while let Some(p) = nodes[j].parent().filter(|&p| p > parent) {
        j = p;
    }
    let prev = &nodes[j];
    prev.in_flow()
        && prev.vis.reflow_motion
        && prev.frame_motion == row.frame_motion
        && (geom.local(nodes, j).bottom() - geom.local(nodes, i).y).abs() <= 1e-3
        && scene.store().is_animating(prev.id, prop::FRAME)
}

#[doc(hidden)] pub struct OffsetApply {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub idx: usize,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub tracing: bool,
    #[doc(hidden)] pub first: bool,
    #[doc(hidden)] pub was_present: bool,
    #[doc(hidden)] pub was_exiting: bool,
    #[doc(hidden)] pub riding: bool,
    #[doc(hidden)] pub transform_quiet: bool,
    #[doc(hidden)] pub rest_base_quiet: bool,
    #[doc(hidden)] pub row_jump: f32,
    #[doc(hidden)] pub reorder_jump: f32,
    #[doc(hidden)] pub turn: Option<[[Spring; 2]; 2]>,
    #[doc(hidden)] pub spring_l: Spring,
    #[doc(hidden)] pub anim_l: Anim,
}

impl RuntimeCore {
    /// Updates `prop::OFFSET` (including sequence resting lift, row-reorder slides, and landing
    /// holds) and returns `(sequence_rest, rotation_playing)` for the rotation pass.
    #[doc(hidden)] pub fn apply_node_offset(
        &mut self,
        node: &Node,
        p: OffsetApply,
        holds: &[(usize, f32)],
        slid: &mut Vec<bool>,
    ) -> (Option<rune_motion::Beat>, bool) {
        let shift = node.vis.offset;
        // A moving sequence plays on top of `El::offset` and `El::rotate`; between plays they
        // aim at its resting pose so a change still springs (`step_loops_into_scene`). While a
        // moving sequence or a non-icon `Rotation` / `RotationPaced` loop actively plays,
        // `step_loops_into_scene` owns `prop::ROTATION` (and `prop::OFFSET` for sequences) so an
        // unrelated commit doesn't start a spring back toward `rest`.
        let sequence_rest = match node.looping.as_deref().map(|l| l.kind) {
            Some(rune_motion::LoopKind::Sequence(q)) if q.moves() => Some(q.rest()),
            _ => None,
        };
        let non_icon_rotation_loop = node.vis.icon.is_none()
            && matches!(
                node.looping.as_deref().map(|l| l.kind),
                Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. })
            );
        let rotation_playing = (sequence_rest.is_some() || non_icon_rotation_loop)
            && !node.looping.as_deref().is_some_and(|l| l.held(self.reduced_motion))
            && self.motion.loop_active(p.id, self.scene.store().node_time(p.id));
        if p.tracing && !p.first && p.was_present && !p.was_exiting && node.instant_changes() && !p.riding {
            self.note_landed_transforms(node, sequence_rest.map(|b| (b.translate, b.rotate)), rotation_playing, p.reorder_jump);
        }
        if (node.looping.is_none() || (sequence_rest.is_some() && !rotation_playing))
            && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
            && (shift != [0.0; 2] || p.reorder_jump != 0.0 || (p.was_present && self.scene.store().has(p.id, prop::OFFSET)))
        {
            let lift = sequence_rest.map_or([0.0; 2], |b| b.translate);
            let to = rune_motion::Vec2::new(shift[0] + lift[0], shift[1] + lift[1]);
            if (p.transform_quiet || self.reduced_motion) && p.reorder_jump == 0.0 {
                if p.rest_base_quiet {
                    self.scene.set(p.id, prop::OFFSET, to);
                } else {
                    self.set_or_complete_reduced(p.id, prop::OFFSET, to, rune_motion::Vec2::ZERO, node.vis.offset_motion.as_deref().copied());
                }
            } else if self.scene.store().target(p.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO) != to {
                if p.row_jump != 0.0 {
                    // The row starts from where it was drawn: a reordered row that drops its
                    // offset slides into its new place.
                    let now = self.scene.get(p.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
                    self.scene.set(p.id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + p.row_jump));
                    if slid.is_empty() { slid.resize(p.node_count, false); }
                    slid[p.idx] = true;
                }
                if let Some([_, axes]) = p.turn {
                    self.scene.animate_offset_axes(p.id, to, axes);
                } else {
                    self.scene.animate(p.id, prop::OFFSET, to, node.vis.offset_motion.as_deref().copied().unwrap_or_else(|| p.spring_l.into()));
                }
            } else if p.reorder_jump != 0.0 {
                self.slide_reordered(p.id, p.reorder_jump, to, p.anim_l);
                if slid.is_empty() { slid.resize(p.node_count, false); }
                slid[p.idx] = true;
            }
        }
        // Held at its landing width, it starts where its anchor child was drawn.
        if let Some(&(_, dx)) = holds.iter().find(|h| h.0 == p.idx)
            && node.looping.is_none()
            && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
        {
            let now = self.scene.get(p.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
            self.scene.set(p.id, prop::OFFSET, rune_motion::Vec2::new(now.x + dx, now.y));
            self.scene.animate(p.id, prop::OFFSET, rune_motion::Vec2::new(shift[0], shift[1]), node.vis.offset_motion.as_deref().copied().unwrap_or_else(|| p.spring_l.into()));
            if slid.is_empty() { slid.resize(p.node_count, false); }
            slid[p.idx] = true;
        }
        (sequence_rest, rotation_playing)
    }
}

/// True when `i` is owned by an active vertical `GrowTrack` row (either as that in-flow row
/// itself or as a descendant with no intervening out-of-flow or non-vertical virtual boundary),
/// matching `apply_growth_stacks`:
/// - excludes `.growth(...)` stacks backed by horizontal strips or 2D grids (`!v.uses_growth_rows()`);
/// - excludes out-of-flow direct children of `.growth(...)` (`!nodes[row].in_flow()`);
/// - excludes anchored overlays (`.above(...)`) and subtrees beneath an intervening out-of-flow
///   or non-vertical virtual ancestor, while preserving a pinned backdrop leaf (such as Markdown's
///   `tb` card background) inside an in-flow growth row.
#[inline]
#[doc(hidden)] pub fn in_vertical_growth_row(
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    i: usize,
) -> bool {
    let mut cur = i;
    while let Some(p) = nodes[cur].parent() {
        if nodes[cur].above.is_some() || (cur != i && !nodes[cur].in_flow()) {
            return false;
        }
        if nodes[p].growth.is_some() {
            let uses_growth = !nodes[p].virtual_list()
                || virtuals
                    .get(nodes[p].path.as_str())
                    .is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows);
            return nodes[cur].in_flow() && uses_growth;
        }
        if nodes[p].virtual_list()
            && virtuals
                .get(nodes[p].path.as_str())
                .is_some_and(|v| !v.uses_growth_rows())
        {
            return false;
        }
        cur = p;
    }
    false
}

/// Marks nodes inside any mounting or reviving `El::mount_whole` subtree (and relocated
/// `El::portal`s owned by it). Leaves `out` empty with zero allocations if none are mounting.
#[doc(hidden)] pub fn mark_mounting_whole_subtrees(
    nodes: &[Node], mount_whole_indices: &[usize], portal_roots: &[usize],
    non_preorder: bool, scene: &Scene, out: &mut Vec<bool>,
) {
    out.clear();
    for &mw in mount_whole_indices {
        let id = nodes[mw].id;
        if scene.slot_of(id).is_none() || matches!(scene.phase(id), Some(PresencePhase::Exiting { .. })) {
            if out.is_empty() { out.resize(nodes.len(), false); }
            out[mw] = true;
        }
    }
    if out.is_empty() { return; }
    for &pr in portal_roots {
        if out[pr] { continue; }
        let Some(owner_path) = nodes[pr].portal_owner_path() else { continue };
        for &mw in mount_whole_indices {
            if !out[mw] { continue; }
            let mw_path = nodes[mw].path.as_str();
            if owner_path == mw_path || owner_path.strip_prefix(mw_path).is_some_and(|r| r.starts_with('/')) {
                out[pr] = true;
                break;
            }
        }
    }
    if !non_preorder {
        for i in 0..nodes.len() {
            if !out[i] && nodes[i].parent().is_some_and(|p| out[p]) { out[i] = true; }
        }
    } else {
        for i in 0..nodes.len() {
            if out[i] { continue; }
            let (mut cur, mut steps) = (nodes[i].parent(), 0usize);
            while let Some(p) = cur {
                if out[p] { out[i] = true; break; }
                steps += 1;
                if steps >= nodes.len() { break; }
                cur = nodes[p].parent();
            }
        }
    }
}
