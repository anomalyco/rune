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
    F_POINTER_LOCK, F_POINTER_MOVE, F_RAISE, F_RETAINED_LAYER, F_RIDE_BOTTOM, F_SECURE, F_STICKY,
    F_TEXT_HELP,
    F_TEXT_HOVER_OFFSET, F_UNMOUNT, classify_node_flags, propagate_secure_flags,
};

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
            own_retired.clear();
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

                    for path_str in own_retired.drain(..) {
                        check_path(&path_str, None);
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
            own_retired.clear();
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

    /// Recomputes node-derived presence flags in a single pass over `self.nodes`.
    /// Returns whether any node has a loop spec.
    #[doc(hidden)] pub fn refresh_node_flags(&mut self) -> bool {
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        versioned_shape_nodes.clear();
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut bits = 0u64;
        let mut fade_stops: Option<[f32; 2]> = None;
        for (node_idx, n) in self.tree.nodes.iter().enumerate() {
            bits |= classify_node_flags(
                node_idx,
                n,
                &mut input_indices.key_layers,
                &mut input_indices.above_overlays,
                &mut input_indices.span_y_nodes,
                &mut input_indices.inputs,
                &mut input_indices.default_buttons,
                &mut input_indices.escape_nodes,
                &mut input_indices.key_up_nodes,
                &mut input_indices.any_press_nodes,
                &mut input_indices.modal_nodes,
                &mut input_indices.portal_roots,
                &mut versioned_shape_nodes,
                |_| {},
                |packed| {
                    if node_idx < present_len {
                        debug_assert!(
                            fade_stops.is_none_or(|prev| prev == packed),
                            "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {fade_stops:?} vs {packed:?}"
                        );
                        fade_stops = Some(packed);
                    }
                },
            );
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        self.apply_node_flags(bits, fade_stops)
    }

    /// Populates node flags, `InputIndices`, `versioned_shape_nodes`, and cached `NodeLists` from
    /// the incremental `prev_summary` covering `0..present_len` plus a scan of only the exiting
    /// tail `present_len..self.tree.nodes.len()`. Falls back to [`Self::refresh_node_flags`] when
    /// the summary does not match the current `self.tree.nodes`.
    #[doc(hidden)] pub fn refresh_node_flags_from_summary(
        &mut self,
        present_len: usize,
    ) -> bool {
        let nodes_gen = self.tree.nodes_gen();
        let total_len = self.tree.nodes.len();
        let nodes_ptr = self.tree.nodes.as_ptr() as usize;
        if !self.commit.apply_scratch.prev_summary.matches(
            nodes_gen,
            present_len,
            total_len,
            nodes_ptr,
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
            self.tree
                .install_node_lists(self.commit.commit_gen, &summary.node_lists, present_len);
            (f.flag_bits, stops)
        };
        for (offset, n) in self.tree.nodes[present_len..].iter().enumerate() {
            let node_idx = present_len + offset;
            bits |= classify_node_flags(
                node_idx,
                n,
                &mut input_indices.key_layers,
                &mut input_indices.above_overlays,
                &mut input_indices.span_y_nodes,
                &mut input_indices.inputs,
                &mut input_indices.default_buttons,
                &mut input_indices.escape_nodes,
                &mut input_indices.key_up_nodes,
                &mut input_indices.any_press_nodes,
                &mut input_indices.modal_nodes,
                &mut input_indices.portal_roots,
                &mut versioned_shape_nodes,
                |_| {},
                |_| {},
            );
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        #[cfg(any(test, feature = "test-helpers"))]
        self.assert_incremental_flags_parity(bits, fade_stops, present_len);
        self.apply_node_flags(bits, fade_stops)
    }

    fn apply_node_flags(&mut self, bits: u64, fade_stops: Option<[f32; 2]>) -> bool {
        self.tree.has_dissolve = (bits & F_DISSOLVE) != 0;
        self.tree.has_ride_bottom = (bits & F_RIDE_BOTTOM) != 0;
        self.tree.has_cache = (bits & F_CACHE) != 0;
        self.tree.has_retained_layer = (bits & F_RETAINED_LAYER) != 0;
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
        self.tree
            .input_indices
            .mark_fresh(nodes_gen, &self.tree.nodes);
        let has_secure = (bits & F_SECURE) != 0;
        if has_secure {
            propagate_secure_flags(&mut self.tree.nodes, (bits & F_NON_PREORDER) == 0);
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
        let preorder = self
            .tree
            .fresh_input_indices()
            .is_some_and(|ix| ix.preorder);
        propagate_secure_flags(&mut self.tree.nodes, preorder);
        self.tree.has_secure_nodes = true;
        self.tree.node_index.mark_committed_secure();
        self.motion.set_has_secure_nodes(true);
        self.commit.apply_scratch.prev_summary.invalidate();
    }

    #[doc(hidden)] pub fn prune_detached_tables(&mut self, prune_paths: bool) -> bool {
        self.prune_detached_tables_inner(prune_paths, None)
    }

    #[doc(hidden)] pub fn prune_detached_tables_from_summary(
        &mut self,
        prune_paths: bool,
        present_len: usize,
    ) -> bool {
        self.prune_detached_tables_inner(prune_paths, Some(present_len))
    }

    fn prune_detached_tables_inner(
        &mut self,
        prune_paths: bool,
        summary_present_len: Option<usize>,
    ) -> bool {
        let any_loop = match summary_present_len {
            Some(present_len) => self.refresh_node_flags_from_summary(present_len),
            None => self.refresh_node_flags(),
        };
        self.paint.prune_caches(
            self.tree.has_cache,
            &self.scene,
            &mut self.text.atlas.resident_caches,
        );
        self.paint.prune_static_scales(&self.scene);
        let tracing = self.tracing();
        self.motion
            .prune_detached(&self.scene, &self.tree.node_index, REVEALS_KEPT, tracing);
        if !self.scroll.scrolls.is_empty() {
            let Self { scroll, scene, tree, .. } = self;
            scroll.scrolls.retain(|id, _| {
                scene.contains(*id)
                    && tree.node_index.get(id).and_then(|&i| tree.nodes.get(i)).is_some_and(|n| n.scroll.is_some())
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
                    .and_then(|&i| self.tree.nodes.get(i));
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
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| !n.virtual_list())
            });
        }
        if !self.commit.virtual_items.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtual_items.retain_matching(|path| {
                tree.path_ids
                    .get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| n.virtual_items())
            });
        }
        if !self.edit.input_scroll.is_empty() {
            let Self { edit, tree, .. } = self;
            edit.input_scroll.retain(|path, _| {
                tree.index_of_path(path).is_some_and(|i| {
                    tree.nodes[i]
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
            self.tree.retired_paths.push(n.path.as_str().to_owned());
        }
        self.hover_pruned(n);
        self.motion.remove_reveal(n.id);
        self.motion.retreating_shadows.remove(&n.id);
        pruned_text_layout
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn prune_exited(&mut self) {
        let _apply_time = (!self.tree.nodes.is_empty())
            .then(|| crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Apply));
        let old_len = self.tree.nodes.len();
        let old_present_len = self.commit.memo.present_len.min(old_len);
        let prev_nodes_gen = self.tree.nodes_gen();
        let mut present_unchanged = self.commit.apply_scratch.prev_summary.matches(
            prev_nodes_gen,
            old_present_len,
            old_len,
            self.tree.nodes.as_ptr() as usize,
        );
        let cur_scene_gen = self.scene.presence_gen();
        let scratch = &self.commit.apply_scratch;
        // Relocated portals keep their old Scene parent until remove_now cascades.
        let prefix_present = !self.tree.has_portal
            && (scratch.prefix_present_scene_gen == Some((prev_nodes_gen, cur_scene_gen))
                || (present_unchanged && scratch.last_apply_scene_gen == Some(cur_scene_gen)));
        let tail_only = !self.tracing()
            && prefix_present
            && self.tree.node_index.is_synced_len(old_len)
            && self.tree.node_index.fits_len(old_present_len);
        self.nodes_replaced();
        let mut remap = std::mem::take(&mut self.commit.apply_scratch.remap);
        let mut pruned_text_layout = false;
        if tail_only {
            debug_assert!(self.tree.nodes[..old_present_len].iter().all(|n| self.scene.contains(n.id)));
            debug_assert!(
                self.commit.memo_reuse.flattened.values().all(|f| f.start + f.len <= old_present_len)
                    && self.commit.memo_reuse.flattened_lists.values().all(|f| f.start + f.len <= old_present_len)
                    && self.commit.memo_reuse.flattened_siblings.values().all(|f| f.start + f.len <= old_present_len),
            );
            remap.clear();
            remap.resize(old_len - old_present_len, None);
            let (mut nodes, mut origins) = (std::mem::take(&mut self.tree.nodes), std::mem::take(&mut self.tree.root_origins));
            types::NodePath::without_retired_tracking(|| {
                let mut write = old_present_len;
                for read in old_present_len..old_len {
                    let id = nodes[read].id;
                    if !self.scene.contains(id) {
                        self.tree.node_index.remove(&id);
                        pruned_text_layout |= self.retire_pruned_node(&mut nodes[read]);
                        continue;
                    }
                    let old_parent = nodes[read].parent();
                    let new_parent = old_parent.and_then(|p| {
                        if p < old_present_len { Some(p) } else { remap[p - old_present_len] }
                    });
                    if new_parent != old_parent {
                        nodes[read].set_parent(new_parent);
                    }
                    if write != read {
                        nodes.swap(write, read); if read < origins.len() { origins.swap(write, read); }
                        self.tree.node_index.insert(id, write);
                    }
                    remap[read - old_present_len] = Some(write);
                    write += 1;
                }
                nodes.truncate(write); origins.truncate(write);
            });
            self.tree.nodes = nodes; self.tree.root_origins = origins;
            self.commit.memo.present_len = old_present_len;
            self.commit.a11y_reused.on_prune_tail(prev_nodes_gen, self.tree.nodes_gen(), old_present_len, &remap);
            self.commit.apply_scratch.prefix_present_scene_gen = Some((self.tree.nodes_gen(), cur_scene_gen));
        } else {
            // Fills last commit's spare buffer and keeps this one as the next spare: a few thousand
            // nodes would otherwise grow a fresh Vec, megabytes, on every frame a node exits.
            let mut old = std::mem::replace(
                &mut self.tree.nodes,
                std::mem::take(&mut self.tree.spare_nodes),
            );
            if self.tracing() {
                self.note_pruned_declared_cuts(&old);
            }
            self.tree.nodes.clear();
            self.tree.nodes.reserve(old.len());
            remap.clear();
            remap.resize(old.len(), None);
            self.tree.node_index.rebuild(old.len());
            types::NodePath::without_retired_tracking(|| {
                for (old_idx, mut n) in old.drain(..).enumerate() {
                    if !self.scene.contains(n.id) {
                        if old_idx < old_present_len {
                            present_unchanged = false;
                        }
                        pruned_text_layout |= self.retire_pruned_node(&mut n);
                        continue;
                    }
                    let old_parent = n.parent();
                    let new_parent = old_parent.and_then(|p| remap[p]);
                    n.set_parent(new_parent);
                    let idx = self.tree.nodes.len();
                    if old_idx < old_present_len && (idx != old_idx || new_parent != old_parent) {
                        present_unchanged = false;
                    }
                    remap[old_idx] = Some(idx); if old_idx < self.tree.root_origins.len() && idx != old_idx { self.tree.root_origins[idx] = self.tree.root_origins[old_idx]; }
                    self.tree.node_index.insert(n.id, idx);
                    self.tree.nodes.push(n);
                }
            });
            self.tree.root_origins.truncate(self.tree.nodes.len()); self.tree.spare_nodes = old;
            self.commit.memo.present_len = remap
                .get(..old_present_len)
                .map_or(0, |s| s.iter().filter(|r| r.is_some()).count());
            self.commit.memo_reuse.on_prune(&remap);
            self.commit.a11y_reused.on_prune(prev_nodes_gen, self.tree.nodes_gen(), &remap);
        }
        self.tree.node_index.mark_synced_unscanned(self.tree.nodes.len()); self.tree.sync_topo_with_present(self.commit.memo.present_len);
        if tail_only {
            debug_assert!(self.tree.node_index.is_synced_len(self.tree.nodes.len()));
        }
        if pruned_text_layout {
            self.text.touch_kept_layouts_now();
            self.text.end_commit();
        }
        remap.clear();
        self.commit.apply_scratch.remap = remap;
        self.tree.prune_exit_slots();
        self.tree.prune_exiting_boxes();
        if present_unchanged && self.commit.memo.present_len == old_present_len {
            self.commit.apply_scratch.prev_summary.mark_valid(
                self.tree.nodes_gen(),
                old_present_len,
                self.tree.nodes.len(),
                self.tree.nodes.as_ptr() as usize,
            );
            self.prune_detached_tables_from_summary(false, old_present_len);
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
    fn assert_incremental_flags_parity(&self, bits: u64, fade_stops: Option<[f32; 2]>, present_len: usize) {
        let (mut key_layers, mut above_overlays, mut span_y_nodes, mut inputs, mut default_buttons) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (
            mut escape_nodes,
            mut key_up_nodes,
            mut any_press_nodes,
            mut modal_nodes,
            mut portal_roots,
            mut shapes,
        ) = (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let mut fresh_bits = 0u64;
        let mut fresh_stops: Option<[f32; 2]> = None;
        for (idx, n) in self.tree.nodes.iter().enumerate() {
            fresh_bits |= classify_node_flags(
                idx,
                n,
                &mut key_layers,
                &mut above_overlays,
                &mut span_y_nodes,
                &mut inputs,
                &mut default_buttons,
                &mut escape_nodes,
                &mut key_up_nodes,
                &mut any_press_nodes,
                &mut modal_nodes,
                &mut portal_roots,
                &mut shapes,
                |_| {},
                |packed| {
                    if idx < present_len {
                        fresh_stops = Some(packed);
                    }
                },
            );
        }
        let idx = &self.tree.input_indices;
        assert_eq!(
            bits, fresh_bits,
            "incremental FlagSummary bits diverged from full scan"
        );
        assert_eq!(
            fade_stops, fresh_stops,
            "incremental fade_stops diverged from full scan"
        );
        assert_eq!(
            self.tree.versioned_shape_nodes, shapes,
            "incremental versioned_shape_nodes diverged"
        );
        assert_eq!(
            idx.key_layers, key_layers,
            "incremental key_layers diverged"
        );
        assert_eq!(
            idx.above_overlays, above_overlays,
            "incremental above_overlays diverged"
        );
        assert_eq!(
            idx.span_y_nodes, span_y_nodes,
            "incremental span_y_nodes diverged"
        );
        assert_eq!(idx.inputs, inputs, "incremental inputs diverged");
        assert_eq!(
            idx.default_buttons, default_buttons,
            "incremental default_buttons diverged"
        );
        assert_eq!(
            idx.escape_nodes, escape_nodes,
            "incremental escape_nodes diverged"
        );
        assert_eq!(
            idx.key_up_nodes, key_up_nodes,
            "incremental key_up_nodes diverged"
        );
        assert_eq!(
            idx.any_press_nodes, any_press_nodes,
            "incremental any_press_nodes diverged"
        );
        assert_eq!(
            idx.modal_nodes, modal_nodes,
            "incremental modal_nodes diverged"
        );
        assert_eq!(
            idx.portal_roots, portal_roots,
            "incremental portal_roots diverged"
        );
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
