//! Dropping detached nodes and pruning per-node tables across commits and finished exits.

use super::*;

/// Reveal states kept for texts that left the tree, newest first: a keyed child that comes back
/// under its old path still shows its words (r349). One that never comes back would otherwise
/// keep its entry, and its path, for the window's life, so only this many stay and the oldest
/// leave.
#[doc(hidden)] pub const REVEALS_KEPT: usize = 64;

#[doc(hidden)] pub mod flags;

#[doc(hidden)] pub use self::flags::FlagSummary;
use self::flags::{
    F_ABOVE, F_BACKDROP_BOUNDARY, F_CACHE, F_DISABLED, F_DISSOLVE, F_DRAWN_LAYOUT,
    F_EXPLICIT_CURSOR, F_GROUP_MOTION, F_GROUP_SCALE, F_HOVER_ALONE, F_HOVER_CHANGE, F_HOVER_GROUP,
    F_HOVER_OR_PRESS, F_HOVER_SCALE, F_HOVER_SHARE, F_ICON_HELP, F_KEY_UP, F_LINK_HELP,
    F_LINK_HOVER, F_LIVE_PIXELS, F_LOOP, F_MOUNT, F_NON_PREORDER, F_PAINT_ORDER, F_PIXEL_ASPECT,
    F_POINTER_LOCK, F_POINTER_MOVE, F_RAISE, F_RIDE_BOTTOM, F_SECURE, F_STICKY,
    F_TEXT_HELP,
    F_TEXT_HOVER_OFFSET, F_UNMOUNT, classify_node_flags, propagate_secure_flags,
};

#[inline]
fn classify_into_indices(
    node_idx: usize,
    n: &Node,
    ix: &mut types::InputIndices,
    shapes: &mut Vec<usize>,
    on_fade_stops: impl FnMut([f32; 2]),
) -> u64 {
    classify_node_flags(
        node_idx, n, &mut ix.key_layers, &mut ix.above_overlays, &mut ix.span_y_nodes,
        &mut ix.inputs, &mut ix.default_buttons, &mut ix.escape_nodes, &mut ix.key_up_nodes,
        &mut ix.any_press_nodes, &mut ix.modal_nodes, &mut ix.portal_roots, shapes, |_| {},
        on_fade_stops,
    )
}

impl RuntimeCore {
    /// Forgets the ids of paths that left with nothing kept under their id, so a session that
    /// mounts many distinct keys (a long virtual list scrolled end to end) doesn't keep them all.
    /// A path whose id still holds scroll, growth or reveal state keeps it, so it comes back
    /// with that state as before.
    ///
    /// Called directly on `rest()` / `trim_unused()` / `trim_after_view_close()` where parked
    /// subtrees are flushed or trimmed, so parked `NodeId`s are dropped here and any surviving
    /// parked entries re-register their `path_ids` cleanly on splice.
    #[doc(hidden)] pub fn prune_path_ids(&mut self) {
        self.prune_path_ids_inner(false);
    }

    fn retain_live_path_ids(&mut self, keep_parked: bool) {
        let Self {
            tree,
            scroll,
            motion,
            commit,
            ..
        } = self;
        tree.path_ids.retain(|_, id| {
            tree.node_index.contains_key(id)
                || (keep_parked && commit.memo_reuse.parked.contains_node_id(*id))
                || scroll.scrolls.contains_key(id)
                || motion.stacks.contains_key(id)
                || motion.grows.contains_key(id)
                || motion.has_reveal(*id)
        });
    }

    fn rebuild_pinned_unmounted_paths(&mut self) {
        self.tree.pinned_unmounted_paths.clear();
        let Self {
            tree,
            scroll,
            motion,
            commit,
            ..
        } = self;
        if scroll.scrolls.is_empty()
            && motion.stacks.is_empty()
            && motion.grows.is_empty()
            && motion.reveals_is_empty()
        {
            return;
        }
        for (path, id) in &tree.path_ids {
            if !tree.node_index.contains_key(id)
                && !commit.memo_reuse.parked.contains_node_id(*id)
                && (scroll.scrolls.contains_key(id)
                    || motion.stacks.contains_key(id)
                    || motion.grows.contains_key(id)
                    || motion.has_reveal(*id))
                && !path.is_empty()
            {
                tree.pinned_unmounted_paths.push(path.as_str().to_owned());
            }
        }
    }

    fn prune_path_ids_inner(&mut self, keep_parked: bool) {
        let parked_count = if keep_parked {
            self.commit.memo_reuse.parked.parked_id_count()
        } else {
            self.commit.memo_reuse.parked.mark_path_ids_pruned();
            self.tree.parked_paths_exact = false;
            0
        };
        if !keep_parked {
            types::NodePath::without_retired_tracking(|| {
                self.tree.pinned_unmounted_paths = Vec::new();
                self.tree.retired_paths = Vec::new();
                types::NodePath::clear_retired();
                if self.tree.path_ids.len() > self.tree.node_index.len() {
                    #[cfg(any(test, feature = "test-helpers"))]
                    record_path_prune_full();
                    self.retain_live_path_ids(false);
                    if self.tree.path_ids.len() > self.tree.node_index.len() {
                        self.rebuild_pinned_unmounted_paths();
                    }
                }
            });
            return;
        }

        if parked_count == 0 {
            self.tree.parked_paths_exact = true;
        }
        let batch = types::NodePath::take_retired();
        let mut own_retired = std::mem::take(&mut self.tree.retired_paths);

        // Only treat `parked_count` as an exact resident count when `prune_path_ids(false)` has
        // not stripped parked entries from `path_ids`. When residency is uncertain, never trust
        // `parked_count` to skip pruning (which could hide detached `Picked` paths).
        let verified_parked = if self.tree.parked_paths_exact {
            parked_count
        } else {
            0
        };
        if self.tree.parked_paths_exact
            && self.tree.path_ids.len() <= self.tree.node_index.len().saturating_add(verified_parked)
        {
            if self.tree.path_ids.len() <= self.tree.node_index.len() {
                self.tree.pinned_unmounted_paths.clear();
            }
            types::NodePath::without_retired_tracking(|| own_retired.clear());
            self.tree.retired_paths = own_retired;
            types::NodePath::recycle_retired_batch(batch);
            return;
        }

        let total_candidates = batch
            .len()
            .saturating_add(own_retired.len())
            .saturating_add(self.tree.pinned_unmounted_paths.len());
        let use_incremental = self.tree.parked_paths_exact
            && !batch.overflowed
            && total_candidates > 0
            && total_candidates.saturating_mul(4) < self.tree.path_ids.len();

        if use_incremental {
            let mut still_pinned = std::mem::take(&mut self.tree.pinned_unmounted_paths);
            types::NodePath::without_retired_tracking(|| {
                let Self {
                    tree,
                    scroll,
                    motion,
                    commit,
                    ..
                } = self;
                let is_non_parked_pin = |id: NodeId| -> bool {
                    scroll.scrolls.contains_key(&id)
                        || motion.stacks.contains_key(&id)
                        || motion.grows.contains_key(&id)
                        || motion.has_reveal(id)
                };

                still_pinned.retain(|path| {
                    let Some(&id) = tree.path_ids.get(path.as_str()) else {
                        return false;
                    };
                    if tree.node_index.contains_key(&id)
                        || commit.memo_reuse.parked.contains_node_id(id)
                    {
                        return false;
                    }
                    if is_non_parked_pin(id) {
                        return true;
                    }
                    tree.path_ids.remove(path.as_str());
                    false
                });

                {
                    let mut check_path = |path_str: &str, expect_addr: Option<usize>| {
                        let own_id = tree
                            .path_ids
                            .get_key_value(path_str)
                            .filter(|(existing, _)| {
                                expect_addr.is_none_or(|addr| existing.ptr_addr() == Some(addr))
                            })
                            .map(|(_, &id)| id);
                        let Some(id) = own_id else {
                            return;
                        };
                        if tree.node_index.contains_key(&id)
                            || commit.memo_reuse.parked.contains_node_id(id)
                        {
                            return;
                        }
                        if is_non_parked_pin(id) {
                            if !still_pinned.iter().any(|p| p == path_str) {
                                still_pinned.push(path_str.to_owned());
                            }
                        } else {
                            tree.path_ids.remove(path_str);
                        }
                    };

                    for path in own_retired.drain(..) {
                        check_path(path.as_str(), None);
                    }
                    for (path_str, addr) in batch.iter() {
                        check_path(path_str, Some(addr));
                    }
                }
                tree.pinned_unmounted_paths = still_pinned;
            });
            self.tree.retired_paths = own_retired;
            types::NodePath::recycle_retired_batch(batch);

            let max_expected = self
                .tree
                .node_index
                .len()
                .saturating_add(verified_parked)
                .saturating_add(self.tree.pinned_unmounted_paths.len());
            if self.tree.path_ids.len() <= max_expected {
                #[cfg(any(test, feature = "test-helpers"))]
                record_path_prune_incremental();
                return;
            }
        } else {
            types::NodePath::without_retired_tracking(|| own_retired.clear());
            self.tree.retired_paths = own_retired;
            types::NodePath::recycle_retired_batch(batch);
        }

        if self.tree.path_ids.len() <= self.tree.node_index.len() {
            self.tree.pinned_unmounted_paths.clear();
            return;
        }
        types::NodePath::without_retired_tracking(|| {
            #[cfg(any(test, feature = "test-helpers"))]
            record_path_prune_full();
            self.retain_live_path_ids(true);
            self.rebuild_pinned_unmounted_paths();
        });
    }

    /// Recomputes node-derived presence flags in a single pass over live slots (present slots in
    /// ascending slot order followed by `exiting_slots`, matching `refresh_node_flags_from_summary`).
    /// Returns whether any node has a loop spec.
    #[doc(hidden)] pub fn refresh_node_flags(&mut self) -> bool {
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        versioned_shape_nodes.clear();
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let mut bits = 0u64;
        let mut fade_stops: Option<[f32; 2]> = None;
        for (node_idx, n) in self.tree.iter_present_slot_nodes() {
            bits |= classify_into_indices(node_idx, n, &mut input_indices, &mut versioned_shape_nodes, |packed| {
                    debug_assert!(
                        fade_stops.is_none_or(|prev| prev == packed),
                        "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {fade_stops:?} vs {packed:?}"
                    );
                    fade_stops = Some(packed);
            });
        }
        for node_idx in self.tree.exiting_slots() {
            let n = self.tree.node(node_idx);
            bits |= classify_into_indices(node_idx, n, &mut input_indices, &mut versioned_shape_nodes, |_| {});
        }
        if versioned_shape_nodes.len() > 1 && !versioned_shape_nodes.is_sorted() {
            versioned_shape_nodes.sort_unstable();
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        self.apply_node_flags(bits, fade_stops)
    }

    /// Populates node flags, `InputIndices`, `versioned_shape_nodes`, and cached `NodeLists` from
    /// the incremental `prev_summary` covering present slots plus a scan of `exiting_slots`. Falls
    /// back to [`Self::refresh_node_flags`] when the summary does not match `self.tree`.
    #[doc(hidden)] pub fn refresh_node_flags_from_summary(&mut self) -> bool {
        let nodes_gen = self.tree.nodes_gen();
        let present_count = self.tree.present_count();
        let live_count = self.tree.live_len();
        let slot_cap = self.tree.slot_cap();
        let storage_ptr = self.tree.storage_ptr();
        if !self.commit.apply_scratch.prev_summary.matches(
            nodes_gen,
            present_count,
            live_count,
            slot_cap,
            storage_ptr,
        ) {
            return self.refresh_node_flags();
        }
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let (mut bits, fade_stops) = {
            let summary = &self.commit.apply_scratch.prev_summary;
            let f = &summary.flags;
            versioned_shape_nodes.clear();
            versioned_shape_nodes.extend_from_slice(&f.versioned_shape_nodes);
            input_indices.key_layers.extend_from_slice(&f.key_layers);
            input_indices
                .above_overlays
                .extend_from_slice(&f.above_overlays);
            input_indices
                .span_y_nodes
                .extend_from_slice(&f.span_y_nodes);
            input_indices.inputs.extend_from_slice(&f.inputs);
            input_indices
                .default_buttons
                .extend_from_slice(&f.default_buttons);
            input_indices
                .escape_nodes
                .extend_from_slice(&f.escape_nodes);
            input_indices
                .key_up_nodes
                .extend_from_slice(&f.key_up_nodes);
            input_indices
                .any_press_nodes
                .extend_from_slice(&f.any_press_nodes);
            input_indices.modal_nodes.extend_from_slice(&f.modal_nodes);
            input_indices
                .portal_roots
                .extend_from_slice(&f.portal_roots);
            let mut stops: Option<[f32; 2]> = None;
            for &(_, packed) in &f.fade_stops {
                debug_assert!(
                    stops.is_none_or(|prev| prev == packed),
                    "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {stops:?} vs {packed:?}"
                );
                stops = Some(packed);
            }
            if self.tree.topo_is_synced() {
                self.tree
                    .install_node_lists_tree(self.commit.commit_gen, &summary.node_lists);
            }
            (f.flag_bits, stops)
        };
        for node_idx in self.tree.exiting_slots() {
            let n = self.tree.node(node_idx);
            bits |= classify_into_indices(node_idx, n, &mut input_indices, &mut versioned_shape_nodes, |_| {});
        }
        if versioned_shape_nodes.len() > 1 && !versioned_shape_nodes.is_sorted() {
            versioned_shape_nodes.sort_unstable();
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        #[cfg(any(test, feature = "test-helpers"))]
        self.assert_incremental_flags_parity(bits, fade_stops);
        self.apply_node_flags(bits, fade_stops)
    }

    fn apply_node_flags(&mut self, bits: u64, fade_stops: Option<[f32; 2]>) -> bool {
        self.tree.has_dissolve = (bits & F_DISSOLVE) != 0;
        self.tree.has_ride_bottom = (bits & F_RIDE_BOTTOM) != 0;
        self.tree.has_cache = (bits & F_CACHE) != 0;
        self.tree.has_pixel_aspect = (bits & F_PIXEL_ASPECT) != 0;
        self.tree.has_drawn_layout = (bits & F_DRAWN_LAYOUT) != 0;
        self.tree.has_mount = (bits & F_MOUNT) != 0;
        self.tree.has_unmount = (bits & F_UNMOUNT) != 0;
        self.tree.has_key_up = (bits & F_KEY_UP) != 0;
        self.tree.has_any_press = !self.tree.input_indices.any_press_nodes.is_empty();
        self.tree.has_link_hover = (bits & F_LINK_HOVER) != 0;
        self.tree.has_text_hover_offset = (bits & F_TEXT_HOVER_OFFSET) != 0;
        self.tree.has_link_help = (bits & F_LINK_HELP) != 0;
        self.tree.has_icon_help = (bits & F_ICON_HELP) != 0;
        self.tree.has_text_help = (bits & F_TEXT_HELP) != 0;
        self.tree.has_pointer_lock = (bits & F_POINTER_LOCK) != 0;
        self.tree.has_hover_alone = (bits & F_HOVER_ALONE) != 0;
        self.tree.has_hover_share = (bits & F_HOVER_SHARE) != 0;
        self.tree.has_hover_change = (bits & F_HOVER_CHANGE) != 0;
        self.tree.has_hover_group = (bits & F_HOVER_GROUP) != 0;
        self.tree.has_group_motion = (bits & F_GROUP_MOTION) != 0;
        self.tree.has_hover_scale = (bits & F_HOVER_SCALE) != 0;
        self.tree.has_group_scale = (bits & F_GROUP_SCALE) != 0;
        self.tree.has_hover_or_press_visuals = (bits & F_HOVER_OR_PRESS) != 0;
        self.tree.has_live_pixels = (bits & F_LIVE_PIXELS) != 0;
        self.tree.input_indices.has_pointer_move = (bits & F_POINTER_MOVE) != 0;
        self.tree.input_indices.has_backdrop_boundary = (bits & F_BACKDROP_BOUNDARY) != 0;
        self.tree.input_indices.preorder = (bits & F_NON_PREORDER) == 0;
        let nodes_gen = self.tree.nodes_gen();
        let slot_cap = self.tree.slot_cap();
        let ptr = self.tree.slots_slice().as_ptr();
        self.tree.input_indices.mark_fresh(nodes_gen, slot_cap, ptr);
        let has_secure = (bits & F_SECURE) != 0;
        if has_secure {
            propagate_secure_flags(&mut self.tree);
            self.tree.node_index.mark_committed_secure();
        }
        self.tree.has_secure_nodes = has_secure;
        self.motion.set_has_secure_nodes(has_secure);
        self.tree.has_disabled = (bits & F_DISABLED) != 0;
        self.tree.has_explicit_cursor = (bits & F_EXPLICIT_CURSOR) != 0;
        self.tree.has_sticky = self.holding() || (bits & F_STICKY) != 0;
        self.tree.has_raise = (bits & F_RAISE) != 0;
        self.tree.has_paint_order = (bits & F_PAINT_ORDER) != 0;
        self.tree.has_above = (bits & F_ABOVE) != 0;
        self.tree.has_portal = !self.tree.input_indices.portal_roots.is_empty();
        self.tree.has_fade_stops = fade_stops.is_some();
        self.tree.fade_stops = fade_stops.unwrap_or([0.0; 2]);
        (bits & F_LOOP) != 0
    }

    /// Repairs `NodeFlags::IN_SECURE`, `has_secure_nodes`, and `prev_summary` whenever an
    /// in-place focus sync (`sync_input_focus`) promotes a mounted input node to secure without a
    /// full `flatten`/`apply` pass.
    #[doc(hidden)] pub fn note_in_place_secure_transition(&mut self) {
        propagate_secure_flags(&mut self.tree);
        self.tree.has_secure_nodes = true;
        self.tree.node_index.mark_committed_secure();
        self.motion.set_has_secure_nodes(true);
        self.commit.apply_scratch.prev_summary.invalidate();
    }

    #[doc(hidden)] pub fn prune_detached_tables(&mut self, prune_paths: bool) -> bool {
        self.prune_detached_tables_inner(prune_paths, false)
    }

    #[doc(hidden)] pub fn prune_detached_tables_from_summary(&mut self, prune_paths: bool) -> bool {
        self.prune_detached_tables_inner(prune_paths, true)
    }

    fn prune_detached_tables_inner(&mut self, prune_paths: bool, use_summary: bool) -> bool {
        let any_loop = if use_summary {
            self.refresh_node_flags_from_summary()
        } else {
            self.refresh_node_flags()
        };
        self.paint.prune_caches(
            self.tree.has_cache,
            &self.tree,
            &self.scene,
            &mut self.text.atlas.resident_caches,
        );
        self.paint.prune_static_scales(&self.tree, &self.scene);
        let tracing = self.tracing();
        self.motion
            .prune_detached(&self.scene, &self.tree.node_index, REVEALS_KEPT, tracing);
        if !self.scroll.scrolls.is_empty() {
            let Self { scroll, scene, tree, .. } = self;
            scroll.scrolls.retain(|id, _| {
                scene_access::contains(tree, scene, *id)
                    && tree.node_index.get(id).and_then(|i| tree.get_node(i)).is_some_and(|n| n.scroll.is_some())
            });
            let scrolls = &scroll.scrolls;
            scroll.requests.prune_missing_viewport(|id| scrolls.contains_key(&id));
        }
        if !self.commit.virtuals.is_empty() {
            let mut detached = Vec::new();
            for path in self.commit.virtuals.keys() {
                let node = self
                    .tree
                    .path_ids
                    .get(path.as_str())
                    .and_then(|id| self.tree.node_index.get(id))
                    .and_then(|i| self.tree.get_node(i));
                if !node.is_some_and(|n| n.virtual_list()) {
                    detached.push((path.clone(), node.is_some()));
                }
            }
            for (path, reused_non_virtual) in detached {
                if let Some(list) = self.commit.virtuals.remove(&path)
                    && !reused_non_virtual
                {
                    self.commit.recent_virtuals.park(path, list);
                }
            }
        }
        {
            let Self { commit, tree, .. } = self;
            commit.recent_virtuals.drop_matching(|path| {
                tree.path_ids
                    .get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|i| tree.get_node(i))
                    .is_some_and(|n| !n.virtual_list())
            });
        }
        if !self.commit.virtual_items.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtual_items.retain_matching(|path| {
                tree.path_ids
                    .get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|i| tree.get_node(i))
                    .is_some_and(|n| n.virtual_items())
            });
        }
        if !self.edit.input_scroll.is_empty() {
            let Self { edit, tree, .. } = self;
            edit.input_scroll.retain(|path, _| {
                tree.index_of_path(path).is_some_and(|i| {
                    tree.node(i)
                        .input
                        .as_ref()
                        .is_some_and(|inp| inp.single_line)
                })
            });
        }
        if prune_paths {
            self.prune_path_ids_inner(true);
        }
        any_loop
    }

    fn retire_pruned_node(&mut self, n: &mut Node) -> bool {
        let mut pruned_text_layout = false;
        if let Some(tl) = n.take_text_layout() {
            pruned_text_layout = true;
            self.text.retire_text_layout(tl);
        }
        if !n.path.is_empty() && self.tree.retired_paths.len() < 2048 {
            self.tree.retired_paths.push(n.path.clone());
        }
        self.hover_pruned(n);
        self.motion.remove_reveal(n.id);
        self.motion.retreating_shadows.remove(&n.id);
        pruned_text_layout
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn prune_exited(&mut self) {
        let _apply_time = (!self.tree.is_empty())
            .then(|| crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Apply));
        let old_present_count = self.tree.present_count();
        let old_live_count = self.tree.live_len();
        let old_slot_cap = self.tree.slot_cap();
        let prev_nodes_gen = self.tree.nodes_gen();
        let mut present_unchanged = self.commit.apply_scratch.prev_summary.matches(
            prev_nodes_gen,
            old_present_count,
            old_live_count,
            old_slot_cap,
            self.tree.storage_ptr(),
        );
        let cur_scene_gen = self.scene.presence_gen();
        let scratch = &self.commit.apply_scratch;
        // Relocated portals keep their old Scene parent until remove_now cascades.
        let prefix_present = !self.tree.has_portal
            && !self.tracing()
            && (scratch.prefix_present_scene_gen == Some((prev_nodes_gen, cur_scene_gen))
                || (present_unchanged && scratch.last_apply_scene_gen == Some(cur_scene_gen)));
        self.nodes_replaced();
        let mut finished = apply_scratch::take_cleared(&mut self.commit.apply_scratch.prune_finished);
        let mut dead_slots = apply_scratch::take_cleared(&mut self.commit.apply_scratch.prune_dead);
        let mut pruned_text_layout = false;
        if prefix_present {
            debug_assert!(self.tree.iter_present_nodes().all(|n| self.scene_contains(n.id)));
            let exiting_len = self.tree.exiting_slots_slice().len();
            let mut write = 0usize;
            types::NodePath::without_retired_tracking(|| {
                for read in 0..exiting_len {
                    let slot = self.tree.exiting_slots_slice()[read];
                    let id = self.tree.node(slot).id;
                    if self.scene_contains_at(slot, id) {
                        self.tree.exiting_slots_mut()[write] = slot;
                        write += 1;
                    } else {
                        let mut n = self.tree.free_slot(slot);
                        self.tree.node_index.remove(&id);
                        pruned_text_layout |= self.retire_pruned_node(&mut n);
                        finished.push((id.0, rune_layout::SlotId(slot as u32)));
                        dead_slots.push(slot);
                    }
                }
                self.tree.exiting_slots_mut().truncate(write);
            });
            if !finished.is_empty() {
                self.commit.layout.release_exiting_slots(finished.drain(..));
            }
            self.commit.apply_scratch.prefix_present_scene_gen =
                Some((self.tree.nodes_gen(), cur_scene_gen));
        } else {
            if self.tracing() {
                let Self { tree, scene, motion, .. } = self;
                let has_cut = tree.iter_nodes().any(|n| {
                    n.vis
                        .cold
                        .get()
                        .is_some_and(|c| c.motion_intent.contains(crate::el::motion::MotionIntent::CUT))
                });
                if has_cut {
                    let limit = tree.live_len();
                    for (i, n) in tree.iter_slot_nodes() {
                        if scene_access::contains_at(tree, scene, i, n.id) {
                            continue;
                        }
                        let (mut cur, mut steps) = (Some(i), 0usize);
                        while let Some(k) = cur {
                            let Some(kn) = tree.get_node(k) else { break };
                            if kn.vis.motion_intent.contains(crate::el::motion::MotionIntent::CUT) {
                                motion.landed.note_gone(
                                    n.path.as_str(),
                                    rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY,
                                );
                                break;
                            }
                            steps += 1;
                            if steps >= limit {
                                break;
                            }
                            cur = kn.parent();
                        }
                    }
                }
            }
            for (s, n) in self.tree.iter_slot_nodes() {
                if !self.scene_contains_at(s, n.id) {
                    dead_slots.push(s);
                }
            }
            types::NodePath::without_retired_tracking(|| {
                for &s in &dead_slots {
                    if !self.tree.is_alive(s) {
                        continue;
                    }
                    if self.tree.is_present(s) {
                        present_unchanged = false;
                        self.commit.layout.mark_slot_exiting(rune_layout::SlotId(s as u32));
                    }
                    let mut n = self.tree.free_slot(s);
                    let id = n.id;
                    self.tree.node_index.remove(&id);
                    pruned_text_layout |= self.retire_pruned_node(&mut n);
                    finished.push((id.0, rune_layout::SlotId(s as u32)));
                }
            });
            if !present_unchanged {
                let root = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
                self.tree.set_root_slot(root);
            }
            let exiting_len = self.tree.exiting_slots_slice().len();
            let mut write = 0usize;
            for read in 0..exiting_len {
                let s = self.tree.exiting_slots_slice()[read];
                if self.tree.is_exiting(s) {
                    self.tree.exiting_slots_mut()[write] = s;
                    write += 1;
                }
            }
            self.tree.exiting_slots_mut().truncate(write);
            if !finished.is_empty() {
                self.commit.layout.release_exiting_slots(finished.drain(..));
            }
        }
        self.tree.node_index.mark_synced_unscanned(self.tree.live_len());
        self.tree.mark_topo_synced();
        if !present_unchanged {
            self.tree.find_app_root();
            self.commit.memo_reuse.evict_dead_roots(&self.tree);
        }
        let cur_nodes_gen = self.tree.nodes_gen();
        let cur_slot_cap = self.tree.slot_cap();
        if !present_unchanged {
            self.commit.a11y_reused.clear();
        } else if cfg!(any(target_arch = "wasm32", any(test, feature = "test-helpers"))) || self.a11y_active() {
            self.commit
                .a11y_reused
                .record_prune(prev_nodes_gen, cur_nodes_gen, cur_slot_cap, &dead_slots);
        } else {
            self.commit.a11y_reused.clear();
        }
        if !dead_slots.is_empty() {
            crate::runtime::hooks::paint::clear_same_id_topo(&mut self.paint);
        } else {
            crate::runtime::hooks::paint::on_identity_nodes_gen(
                &mut self.paint,
                prev_nodes_gen,
                cur_nodes_gen,
            );
        }
        if pruned_text_layout {
            self.text.touch_kept_layouts_now();
            self.text.end_commit();
        }
        finished.clear();
        dead_slots.clear();
        self.commit.apply_scratch.prune_finished = finished;
        self.commit.apply_scratch.prune_dead = dead_slots;
        self.tree.prune_exit_slots();
        self.tree.prune_exiting_boxes();
        if present_unchanged && self.tree.present_count() == old_present_count {
            self.commit.apply_scratch.prev_summary.mark_valid(
                cur_nodes_gen,
                old_present_count,
                self.tree.live_len(),
                cur_slot_cap,
                self.tree.storage_ptr(),
            );
            self.prune_detached_tables_from_summary(false);
        } else {
            self.commit.apply_scratch.prev_summary.invalidate();
            self.prune_detached_tables(false);
        }
        if !self.paint.layer_paint_order().is_empty()
            || !self.tree.exit_slots.is_empty()
            || !self.motion.flying.is_empty()
            || self.tree.has_sticky
            || self.tree.has_raise
            || self.tree.has_paint_order
            || self.tree.has_above
            || self.tree.has_portal
        {
            self.update_layer_paint_order();
        }
        self.refresh_modal_index();
        // A removed element's live sources (a `Pixels` stream) stop waking this window.
        if self.frame.has_live_subscriptions() {
            let keep = self.frame.live.dirty();
            self.subscribe_live();
            self.frame.live.pruned(keep);
        }
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl RuntimeCore {
    fn assert_incremental_flags_parity(&self, bits: u64, fade_stops: Option<[f32; 2]>) {
        let (mut fresh_ix, mut shapes) = (types::InputIndices::default(), Vec::new());
        let (mut fresh_bits, mut fresh_stops) = (0u64, None);
        for (idx, n) in self.tree.iter_present_slot_nodes() {
            fresh_bits |= classify_into_indices(idx, n, &mut fresh_ix, &mut shapes, |p| fresh_stops = Some(p));
        }
        for idx in self.tree.exiting_slots() {
            fresh_bits |= classify_into_indices(idx, self.tree.node(idx), &mut fresh_ix, &mut shapes, |_| {});
        }
        if shapes.len() > 1 && !shapes.is_sorted() {
            shapes.sort_unstable();
        }
        let idx = &self.tree.input_indices;
        assert_eq!(bits, fresh_bits, "incremental FlagSummary bits diverged from full scan");
        assert_eq!(fade_stops, fresh_stops, "incremental fade_stops diverged from full scan");
        assert_eq!(self.tree.versioned_shape_nodes, shapes, "incremental versioned_shape_nodes diverged");
        assert_eq!(idx.key_layers, fresh_ix.key_layers, "incremental key_layers diverged");
        assert_eq!(idx.above_overlays, fresh_ix.above_overlays, "incremental above_overlays diverged");
        assert_eq!(idx.span_y_nodes, fresh_ix.span_y_nodes, "incremental span_y_nodes diverged");
        assert_eq!(idx.inputs, fresh_ix.inputs, "incremental inputs diverged");
        assert_eq!(idx.default_buttons, fresh_ix.default_buttons, "incremental default_buttons diverged");
        assert_eq!(idx.escape_nodes, fresh_ix.escape_nodes, "incremental escape_nodes diverged");
        assert_eq!(idx.key_up_nodes, fresh_ix.key_up_nodes, "incremental key_up_nodes diverged");
        assert_eq!(idx.any_press_nodes, fresh_ix.any_press_nodes, "incremental any_press_nodes diverged");
        assert_eq!(idx.modal_nodes, fresh_ix.modal_nodes, "incremental modal_nodes diverged");
        assert_eq!(idx.portal_roots, fresh_ix.portal_roots, "incremental portal_roots diverged");
    }
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static PATH_PRUNE_INCREMENTAL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PATH_PRUNE_FULL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
fn record_path_prune_incremental() {
    PATH_PRUNE_INCREMENTAL.with(|c| c.set(c.get().wrapping_add(1)));
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
fn record_path_prune_full() {
    PATH_PRUNE_FULL.with(|c| c.set(c.get().wrapping_add(1)));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn path_prune_stats() -> (u64, u64) {
    (
        PATH_PRUNE_INCREMENTAL.with(std::cell::Cell::get),
        PATH_PRUNE_FULL.with(std::cell::Cell::get),
    )
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_path_prune_stats() {
    PATH_PRUNE_INCREMENTAL.with(|c| c.set(0));
    PATH_PRUNE_FULL.with(|c| c.set(0));
}
