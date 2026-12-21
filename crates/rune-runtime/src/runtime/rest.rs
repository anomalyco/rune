//! Rest-time memory release across the runtime's owning subsystems and companion thread-local caches.

use super::*;

#[doc(hidden)] pub mod companion;
#[doc(hidden)] pub mod overscan;
#[doc(hidden)] pub mod residency;
#[doc(hidden)] pub mod text_release;
#[doc(hidden)] pub use companion::CompanionStore;
pub use companion::{
    is_live_commit, runtime_commit_generation, runtime_slot, runtime_slot_with_trim,
};
#[doc(hidden)] pub use rune_core::rest_hooks::hash_usable_cap;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
pub use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

#[doc(hidden)] pub fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
    let cap = (v.len().saturating_mul(2)).max(floor);
    if v.capacity() > cap { v.shrink_to(cap); }
}

#[doc(hidden)] pub fn shrink_clear<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > floor { v.shrink_to(floor); }
}

#[doc(hidden)] pub fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
    let cap = (m.len().saturating_mul(2)).max(floor);
    if m.capacity() > hash_usable_cap(cap) { m.shrink_to(cap); }
}

#[doc(hidden)] pub fn shrink_set<K: Eq + std::hash::Hash, S: std::hash::BuildHasher>(s: &mut std::collections::HashSet<K, S>, floor: usize) {
    let cap = (s.len().saturating_mul(2)).max(floor);
    if s.capacity() > hash_usable_cap(cap) { s.shrink_to(cap); }
}

impl paint_state::PaintState {
    /// Retained CPU heap bytes of paint instances, marks, `PaintKeep`, and paint scratch.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self, inst_cap: usize, marks_cap: usize) -> usize {
        inst_cap
            .saturating_mul(size_of::<Instance>())
            .saturating_add(marks_cap.saturating_mul(size_of::<u32>()))
            .saturating_add(hooks::paint::keep_retained_bytes(self))
            .saturating_add(self.scratch_retained_bytes())
            .saturating_add(self.spatial.heap_bytes())
    }

    /// Syncs `rune.runtime.paint` (`RuntimeCore.instances`/`marks` + `PaintKeep` + paint scratch).
    #[inline]
    #[doc(hidden)] pub fn sync_paint_gauge(&mut self, inst_cap: usize, marks_cap: usize) {
        if procwatch::gauges_enabled() {
            self.paint_gauge.set(self.retained_bytes(inst_cap, marks_cap));
        }
    }
}

impl types::TreeState {
    #[doc(hidden)] pub fn rest(&mut self, drop_spare: bool, memo: Option<&crate::memo::MemoCache>) {
        let live = self.nodes.len();
        let input_fresh = self.fresh_input_indices().is_some();
        shrink_vec(&mut self.nodes, 64);
        shrink_vec(&mut self.root_origins, 64);
        shrink_vec(&mut self.topo, 64);
        // On periodic active trims with recent commits keep spare_nodes large enough to ping-pong
        // the current tree without reallocating on the next commit; on true idle rest or after a
        // 30 s sustained-trim window with zero commits release it completely.
        if drop_spare {
            self.spare_nodes = Vec::new();
        } else {
            self.spare_nodes.clear();
            let spare_cap = live.max(64);
            if self.spare_nodes.capacity() > spare_cap.saturating_mul(2) {
                self.spare_nodes.shrink_to(spare_cap);
            }
        }
        self.node_index.rest(&self.nodes);
        shrink_vec(&mut self.built_ids, 64);
        shrink_map(&mut self.path_ids, 64);
        shrink_map(&mut self.exit_slots, 16);
        shrink_map(&mut self.local_overrides, 16);
        shrink_map(&mut self.exiting_boxes, 16);
        shrink_vec(&mut self.aspect_snap, 16);
        self.exit_mask.rest(live);
        shrink_vec(&mut self.versioned_shape_nodes, 16);
        self.input_indices.rest();
        if input_fresh {
            let nodes_gen = self.nodes_gen();
            self.input_indices.mark_fresh(nodes_gen, &self.nodes);
        }
        self.key_index.rest();
        self.lists.rest();
        self.report_gates.rest();
        self.sync_nodes_gauge(memo);
    }
}

impl hit::HitState {
    #[doc(hidden)] pub fn rest(&mut self) {
        shrink_vec(&mut self.hits, 64);
        shrink_vec(&mut self.wheel_hits, 32);
        shrink_vec(&mut self.overlay_hits, 32);
        shrink_vec(&mut self.help_hits, 32);
        shrink_vec(&mut self.drop_hits, 32);
        shrink_vec(&mut self.spatial_runs, 0);
        shrink_vec(&mut self.wheel_spatial_runs, 0);
        shrink_vec(&mut self.help_spatial_runs, 0);
        shrink_vec(&mut self.drop_spatial_runs, 0);
        self.clear_disabled_cursor_cache();
        self.clear_grids();
    }

    #[doc(hidden)] pub fn release_hidden(&mut self) {
        self.hits = Vec::new();
        self.wheel_hits = Vec::new();
        self.overlay_hits = Vec::new();
        self.help_hits = Vec::new();
        self.help_held = None;
        self.drop_hits = Vec::new();
        self.spatial_runs = Vec::new();
        self.wheel_spatial_runs = Vec::new();
        self.help_spatial_runs = Vec::new();
        self.drop_spatial_runs = Vec::new();
        self.has_spatial_overlay_hit = false;
        self.clear_disabled_cursor_cache();
        self.clear_grids();
    }
}

impl requests::ScrollTables {
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool) {
        shrink_vec(&mut self.stuck, 32);
        self.sticky_nodes.shrink_to_fit();
        self.sticky_frame.rest(32, idle_rest);
        shrink_vec(&mut self.sticky_bands, 32);
        shrink_map(&mut self.fold_sections, 16);
        shrink_map(&mut self.scrolls, 16);
        self.requests.rest();
    }
}

fn node_has_pixels(n: &Node) -> bool {
    n.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
        || n.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
        || n.input.as_ref().is_some_and(|i| i.has_pixel_closures())
}

impl RuntimeCore {
    /// Drops uploaded image atlas pages and every `Pixels` / `Image` reference kept in the last
    /// committed tree, spare node buffer, memo cache and virtual list tables, marking the view
    /// dirty so the next visible frame rebuilds and re-uploads any image the view still shows.
    ///
    /// Called when a window or overlay hides, goes unseen/rested, or changes state while hidden,
    /// so `Pixels` handles the app drops while hidden are freed immediately without showing the
    /// window. Does nothing (and leaves memos and `dirty` untouched) when the runtime holds no
    /// image pages or `Pixels` references.
    #[doc(hidden)] pub fn drop_images(&mut self) {
        let mut dropped = self.images.clear();
        if !self.tree.spare_nodes.is_empty() {
            let had_spare = self.tree.spare_nodes.iter().any(node_has_pixels);
            self.tree.spare_nodes.clear();
            dropped |= had_spare;
        }
        let has_tree_pixels = self.tree.nodes.iter().any(node_has_pixels);
        let has_memo_pixels = self.commit.memo_has_pixels();
        let has_virtual_pixels = self.commit.virtual_inputs.values().any(|i| i.has_pixel_closures())
            || self.commit.virtuals.values().any(|v| {
                v.selection.stored.values().any(crate::memo::el_has_pixels)
                    || v.selection.pins.has_pill_images()
            });
        if dropped || has_tree_pixels || has_memo_pixels || has_virtual_pixels {
            // Clear memos first so `Cold` / `SharedBox` refcounts drop to 1 before mutating in place.
            self.commit.clear_memo();
        }
        if has_tree_pixels {
            for node in &mut self.tree.nodes {
                if node.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
                    && let Some(vis) = node.vis.cold.get_mut_if_some()
                {
                    vis.pixels = None;
                    vis.image_menu = None;
                }
                if node.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
                    && let Some(text) = node.text_mut()
                    && let Some(cold) = text.cold.get_mut_if_some()
                {
                    for pill in &mut cold.pills {
                        pill.image = None;
                        if let Some(bare) = pill.bare.as_mut() {
                            bare.image = None;
                        }
                    }
                }
                if let Some(input) = node.input_mut() {
                    input.clear_pixel_closures();
                }
            }
            let before_gen = self.tree.nodes_gen();
            self.tree.nodes_changed();
            self.tree.on_identity_nodes_gen(before_gen, self.tree.nodes_gen());
            self.tree.lists.forget();
            dropped = true;
        }
        if has_virtual_pixels {
            for input in self.commit.virtual_inputs.values_mut() {
                input.clear_pixel_closures();
            }
            for v in self.commit.virtuals.values_mut() {
                if v.selection.stored.values().any(crate::memo::el_has_pixels) {
                    v.selection.stored.clear();
                }
                v.selection.pins.clear_pill_images();
            }
            dropped = true;
        }
        if dropped || has_memo_pixels {
            hooks::paint::invalidate_idle(&mut self.paint);
            self.commit.dirty = true;
        }
    }

    /// Drops in-flight text flights, cached glyph and icon masks, outline records, cached glyph
    /// runs and cached text quads when a hidden non-prewarmed overlay gives its GPU surface back.
    /// The next visible frame places what it draws again.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn drop_hidden_masks(&mut self) {
        hooks::paint::invalidate_idle(&mut self.paint);
        self.motion.clear_flights();
        self.text.release_masks();
        hooks::paint::clear_text_and_gradient_quads(&mut self.paint);
        self.paint.clear_isolated_caches();
    }

    /// Releases CPU glyph/icon/image atlas backing stores and rest-retained text, layout, paint,
    /// and hit-test caches when a closed/hidden window drops its GPU (`Host::release`,
    /// `release_gpu_when_closed`) or a browser tab hides (`platform/web/input/dom.rs::commit_hidden`).
    /// Preserves node identities, focus, scroll offsets, editing state, scene tracks, and
    /// background timers/wakes, and marks the view dirty so the next `build_for_show()` or visible
    /// frame rebuilds and re-uploads cleanly on reopen.
    #[doc(hidden)] pub fn release_hidden(&mut self) {
        self.host.companion.note_rest_commits(self.commit.commits);
        self.drop_images();
        let mut hidden_boxes = Vec::with_capacity(self.tree.nodes.len());
        if !self.tree.nodes.is_empty() {
            let geom = self.geom();
            for (i, n) in self.tree.nodes.iter().enumerate() {
                if !n.geom_flags.is_exiting() {
                    let r = geom.local(&self.tree.nodes, i);
                    let inset = geom.inset(n);
                    hidden_boxes.push((n.id, rune_layout::BoxLayout { x: r.x, y: r.y, w: r.w, h: r.h, inset }));
                }
            }
            hidden_boxes.sort_unstable_by_key(|&(id, _)| id.0);
        }
        for node in &mut self.tree.nodes {
            if !node.geom_flags.is_exiting() {
                let zt = node.geom_flags.0 & types::NodeGeomFlags::ZERO_TARGET;
                node.geom_flags = types::NodeGeomFlags(types::NodeGeomFlags::HIDDEN_BOX | zt);
            }
            if node.has_text() {
                node.set_text_layout(None);
                node.set_text_epoch(0);
            }
        }
        self.tree.hidden_boxes = hidden_boxes;
        self.tree.local_overrides = HashMap::default();
        shrink_vec(&mut self.tree.root_origins, 64);
        shrink_vec(&mut self.tree.topo, 64);
        self.kbd.swap_topo = Vec::new();
        self.tree.spare_nodes = Vec::new();
        self.tree.built_ids = Vec::new();
        let before_gen = self.tree.nodes_gen();
        self.tree.nodes_changed();
        self.tree.on_identity_nodes_gen(before_gen, self.tree.nodes_gen());
        self.tree.built = false;
        self.tree.has_released_text_layouts = false;
        self.instances = Vec::new();
        self.marks = Vec::new();
        self.surfaces = Vec::new();
        self.motion.clear_flights();
        self.motion.launches_mut().clear_recent_sources();
        self.text.release_hidden();
        hooks::clear_stroke_cache();
        self.paint.release_hidden();
        self.hit.release_hidden();
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        self.edit.selectable.rest();
        self.commit.clear_memo();
        self.commit.layout = LayoutEngine::with_capacity(0);
        self.commit.rest();
        self.commit.panic.trim_boundaries(Some(self.now_clock()));
        self.commit.dirty = true;
        self.commit.relayout = true;
        self.tree.sync_nodes_gauge(None);
        self.tree.clear_seen_scratch();
        self.commit.sync_scene_gauge(&self.scene);
        self.sync_interaction_gauge();
        rune_core::shrink_tracked_slab();
        types::sync_tracked_slab_gauge();
    }

    fn shrink_frame_tables(&mut self, idle_rest: bool) {
        let live_nodes = self.tree.nodes.len();
        let live_inst = self.instances.len();
        let live_hits = [
            self.hit.hits.len(),
            self.hit.wheel_hits.len(),
            self.hit.overlay_hits.len(),
            self.hit.help_hits.len(),
            self.hit.drop_hits.len(),
        ];
        paint_state::shrink_live_vec(&mut self.instances, 64, idle_rest);
        if self.track_marks && !self.marks.is_empty() {
            paint_state::shrink_live_vec(&mut self.marks, 64, idle_rest);
        } else {
            if !self.marks.is_empty() {
                hooks::paint::invalidate_keep_and_idle(&mut self.paint, false);
            }
            self.marks = Vec::new();
        }
        let live_marks = self.marks.len();
        shrink_vec(&mut self.surfaces, 16);
        self.hit.rest();
        if let Some(scope) = self.kbd.modal_scope.as_mut() {
            scope.rest();
        }
        if idle_rest {
            self.kbd.swap_topo = Vec::new();
        } else {
            shrink_clear(&mut self.kbd.swap_topo, 64);
        }
        self.scroll.rest(idle_rest);
        if idle_rest {
            hooks::clear_stroke_cache();
        } else {
            hooks::trim_stroke_cache();
        }
        let live_sticky_frames = self.scroll.sticky_frame.frames_len();
        self.paint.rest(live_nodes, live_inst, live_hits, live_marks, live_sticky_frames, idle_rest, &self.tree);
        self.paint.sync_paint_gauge(self.instances.capacity(), self.marks.capacity());
        self.pointer.rest();
        self.edit.rest();
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        self.edit.selectable.rest();
        self.frame.rest();
        shrink_vec(&mut self.events, 32);
        self.scene.shrink_to_live();
        self.commit.sync_scene_gauge(&self.scene);
        self.sync_interaction_gauge();
        rune_core::shrink_tracked_slab();
        types::sync_tracked_slab_gauge();
        if let Some(a11y) = self.host.a11y_slot_mut() {
            a11y.rest();
        }
    }

    /// Skips rebuilding `pinned_unmounted_paths` when `path_ids` is already pruned and every
    /// tracked unmounted pin still holds scroll, growth, or reveal state, keeping repeated
    /// `rest()` calls allocation-free while preserving `prune_path_ids` postconditions.
    fn prune_path_ids_if_needed(&mut self) {
        let already_pruned = !self.tree.parked_paths_exact
            && self.commit.memo_reuse.parked.parked_id_count() == 0
            && self.tree.retired_paths.is_empty()
            && self.tree.path_ids.len()
                == self
                    .tree
                    .node_index
                    .len()
                    .saturating_add(self.tree.pinned_unmounted_paths.len())
            && self.tree.pinned_unmounted_paths.iter().all(|path| {
                self.tree.path_ids.get(path.as_str()).is_some_and(|id| {
                    !self.tree.node_index.contains_key(id)
                        && (self.scroll.scrolls.contains_key(id)
                            || self.motion.stacks.contains_key(id)
                            || self.motion.grows.contains_key(id)
                            || self.motion.has_reveal(*id))
                })
            });
        if already_pruned {
            self.commit.memo_reuse.parked.mark_path_ids_pruned();
            self.tree.retired_paths = Vec::new();
            types::NodePath::without_retired_tracking(types::NodePath::clear_retired);
            return;
        }
        self.prune_path_ids();
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): releases
    /// stale text layouts (keeping the last commit and every layout or elision still held by a
    /// live node), unshown image atlas slots and empty pages (preserving `shown` slots, deferred
    /// rects, and shared animated decoders, while shrinking 4x oversized shelf pages and flagging
    /// movable sparse high-`y` slots for downward relocation), orphaned path IDs, oversized
    /// node/commit/paint/motion/a11y scratch capacity (with 2x live headroom), and dormant scene
    /// slots (when no spring, exit, or travel is running), plus per-runtime companion soft-trim
    /// callbacks and thread-local soft-trim hooks (which sweep stale entries while preserving live
    /// sibling windows). Drops cold memos unmounted for `>= 15 s` of clock time (with their cold
    /// parents; never live or live-reachable ones), keeps younger in-grace cold memos and parked
    /// virtual lists warm, skips full companion thread-local rest hooks, O(words) rewind-tape
    /// compaction (shrinking only slack rewind buffer capacities with 2× hysteresis), and
    /// `App::on_rest`, never disturbs active loops or springs, and never marks the view dirty.
    #[doc(hidden)] pub fn trim_unused(&mut self) {
        // Release `spare_nodes` elements before trimming text/images so stale `Rc<Layout>`
        // references from prior commits drop their strong counts on this pass; if zero view
        // commits occurred in the last 30 s window, drop `spare_nodes`'s backing buffer too.
        let drop_spare = self.host.companion.record_trim_commits(self.commit.commits);
        self.prune_path_ids_if_needed();
        let now_s = self.now_clock();
        self.commit.trim_unused(now_s);
        if drop_spare {
            self.compact_layout_at_rest();
        }
        self.tree.rest(drop_spare, Some(&self.commit.memo));
        self.evict_offscreen_text(paint_state::TRIM_EVICT_VIEWPORTS, std::time::Duration::MAX);
        self.text.trim_unused();
        if rune_core::render_used::image_used() {
            self.images.trim_unused();
        }
        self.motion.rest(&self.tree.node_index);
        #[cfg(not(target_arch = "wasm32"))]
        self.motion.trim_unused();
        self.shrink_frame_tables(false);
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.trim_unused();
        }
        self.host.companion.trim_unused(self.commit.commits);
        run_thread_trim_hooks();
        self.note_post_trim_retired_paragraphs();
    }

    /// Arms a quiet follow-up frame when an out-of-frame trim (`trim_unused` or
    /// `trim_after_view_close`) enqueues retired paragraph layouts, preserving `IdleBuildSkip`
    /// and `text_fill_only_animating()` without marking the view dirty.
    fn note_post_trim_retired_paragraphs(&mut self) {
        if !self.text.has_retired_paragraphs() {
            return;
        }
        self.motion.add_anim_sources(AnimSource::TEXT_FILL);
        self.animating = true;
        self.schedule_wakes([std::time::Duration::ZERO]);
    }

    /// Post-close cold-cache trim requested via [`Tx::request_cold_trim`]: drops `spare_nodes`
    /// elements so closed-view `Rc<Layout>` handles release immediately, flushes cold memos,
    /// parked subtrees, and `recent_virtuals`, evicts unreferenced stale `TextSystem` layouts down
    /// to `512 KiB` and resets oversized `LayoutContext` scratch, trims unshown images and frame
    /// scratch tables, and runs registered companion `trim_unused` hooks without marking the view
    /// dirty or disturbing mounted views or active loops.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn trim_after_view_close(&mut self) {
        self.commit.trim_after_view_close();
        self.commit.panic.trim_boundaries(Some(self.now_clock()));
        self.prune_path_ids_if_needed();
        self.tree.rest(true, Some(&self.commit.memo));
        if self.text.trim_after_view_close() {
            hooks::paint::invalidate_keep_and_idle(&mut self.paint, true);
            self.invalidate();
        }
        if rune_core::render_used::image_used() {
            self.images.trim_unused();
        }
        self.motion.rest(&self.tree.node_index);
        #[cfg(not(target_arch = "wasm32"))]
        self.motion.trim_unused();
        self.shrink_frame_tables(false);
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.trim_unused();
        }
        self.host.companion.trim_unused(self.commit.commits);
        run_thread_trim_hooks();
        self.note_post_trim_retired_paragraphs();
    }

    /// Executes [`Self::trim_after_view_close`] once if a handler requested [`Tx::request_cold_trim`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn apply_pending_cold_trim(&mut self) -> bool {
        if !self.take_cold_trim() {
            return false;
        }
        self.trim_after_view_close();
        true
    }

    /// Releases cached layouts, dormant scene slots, spare node/paint/memo capacity and companion
    /// thread-local caches not needed to redraw the current view. Called once when a window or
    /// overlay rests (`window::rest`). Callers resting an unseen/hidden surface call
    /// [`Self::drop_images`] first so retained `Pixels` references and CPU image atlas pages go too.
    #[doc(hidden)] pub fn rest(&mut self) {
        self.rest_inner(false);
    }

    /// Unseen rest (`GiveBackAll`) while a GPU image budget is active: demotes all image heads to
    /// `Volatile` (keeping shared tails resident) instead of dropping every image handle and atlas
    /// page, so re-showing the window draws visible images immediately with zero reload.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn rest_unseen(&mut self) {
        self.rest_inner(true);
    }

    /// Trims budgeted GPU image residency on OS memory pressure and remaps any compacted slots.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn on_memory_pressure(&mut self, critical: bool, unseen: bool) {
        if critical || unseen {
            self.text.flush_retired_paragraphs();
            if self.commit.spare_layout.take().is_some() {
                self.commit.sync_layout_gauge();
            }
        }
        if rune_core::render_used::image_used() {
            if !unseen { self.classify_settled_image_visibility(); }
            let pinned = self.element_shader_pinned_rects();
            let moved = self.images.on_memory_pressure_with_moves(critical, unseen, |p, r| slot_overlaps_pinned(p, r, &pinned));
            self.finish_compacted_image_moves(&moved);
        }
    }

    /// Invalidates `UploadPrefixTracker` after a visible-only quiet settlement.
    #[inline]
    #[doc(hidden)] pub fn invalidate_upload_prefix(&mut self) { hooks::paint::invalidate_upload_prefix(&mut self.paint); }

    fn finish_compacted_image_moves(&mut self, moved: &[crate::pixels::RelocatedSlot]) {
        if moved.is_empty() { return; }
        self.remap_compacted_image_uvs(moved);
        hooks::paint::invalidate_keep_and_idle(&mut self.paint, true);
    }

    fn element_shader_pinned_rects(&self) -> Vec<(usize, [f32; 4])> {
        self.element_shaders().iter()
            .flat_map(|d| d.textures.iter().filter_map(|t| t.page.map(|p| (p as usize, t.atlas_uv))))
            .collect()
    }

    fn compact_layout_at_rest(&mut self) {
        if self.commit.layout.needs_compact_at_rest() {
            let (nodes, memo_reuse) = (&mut self.tree.nodes, &mut self.commit.memo_reuse);
            self.commit.layout.trim_with_parked(
                true,
                None,
                |me, slot| {
                    debug_assert!((me as usize) < nodes.len());
                    if let Some(n) = nodes.get_mut(me as usize) {
                        n.taffy = slot;
                    }
                },
                |table| memo_reuse.remap_parked_slots(table),
            );
            self.commit.sync_layout_gauge();
        }
    }

    fn rest_inner(&mut self, unseen_budgeted: bool) {
        self.host.companion.note_rest_commits(self.commit.commits);
        self.commit.rest();
        self.compact_layout_at_rest();
        self.commit.panic.trim_boundaries(Some(self.now_clock()));
        self.prune_path_ids_if_needed();
        self.tree.rest(true, Some(&self.commit.memo));
        self.defer_idle_eager_scroll_overscan();
        self.evict_offscreen_text(paint_state::REST_EVICT_VIEWPORTS, std::time::Duration::MAX);
        self.release_offscreen_text_layouts();
        if self.text.rest_held_only() {
            hooks::paint::invalidate_keep_and_idle(&mut self.paint, true);
            self.invalidate();
        }
        self.trim_idle_node_paragraphs();
        if rune_core::render_used::image_used() {
            if unseen_budgeted {
                self.images.rest_unseen();
            } else {
                self.classify_settled_image_visibility();
                let pinned = self.element_shader_pinned_rects();
                let moved = self.images.rest_with_moves_pinned_quiet(|page, rect| {
                    slot_overlaps_pinned(page, rect, &pinned)
                });
                self.finish_compacted_image_moves(&moved);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.motion.rest_rewind();
        self.motion.rest(&self.tree.node_index);
        self.shrink_frame_tables(true);
        self.host.companion.rest(self.commit.commits);
        if self.host.companion.mark_at_rest() {
            run_thread_rest_hooks();
        } else {
            run_thread_trim_hooks();
        }
    }

    /// Whether incremental off-screen `virtual_fill` hydration is the sole pending frame work.
    #[inline]
    #[doc(hidden)] pub fn virtual_fill_sole_pending(&self) -> bool {
        let fill_due = self.commit.virtual_fill.resuming(self.clock)
            || self.commit.virtual_fill.is_active()
            || self.commit.virtual_items.fill_resuming(self.clock);
        fill_due
            && !self.has_active_scroll_coast()
            && !self.wheel_gesture_active()
            && (self.anim_sources() == 0 || self.anim_sources() == AnimSource::VIRTUAL_FILL)
    }

    /// Fast post-`on_rest` image atlas sweep used after unseen `GiveBackAll` (`all == true`).
    #[doc(hidden)] pub fn sweep_images_after_on_rest(&mut self, unseen_budgeted: bool) {
        if !rune_core::render_used::image_used() || self.images.pages.is_empty() { return; }
        if unseen_budgeted { self.images.rest_unseen(); return; }
        self.classify_settled_image_visibility();
        let pinned = self.element_shader_pinned_rects();
        let moved = self.images.rest_with_moves_pinned(|p, r| slot_overlaps_pinned(p, r, &pinned));
        self.finish_compacted_image_moves(&moved);
    }

    /// Classifies settled `ImageAtlas` slots as `on_screen: true/false`; images inside any
    /// `Kind::Layer` scope or referenced by element shaders are conservatively kept `on_screen: true`.
    fn classify_settled_image_visibility(&mut self) {
        let (vp_w, vp_h) = ((self.viewport.0 * self.env.scale).ceil() as i32, (self.viewport.1 * self.env.scale).ceil() as i32);
        if self.instances.is_empty() || vp_w <= 0 || vp_h <= 0 || self.images.pages.is_empty() { return; }
        let (mut visible_quads, mut layer_depth) = (Vec::new(), 0usize);
        for inst in &self.instances {
            match inst.kind() {
                Some(crate::render::Kind::Layer) => layer_depth += 1,
                Some(crate::render::Kind::LayerEnd) => { if layer_depth == 0 { return; } layer_depth -= 1; }
                Some(crate::render::Kind::Image) => {
                    let page_f = inst.params[0];
                    let sid = inst.spatial_id();
                    let on_screen = layer_depth > 0
                        || if sid == 0 {
                            inst.pixel_bounds(vp_w, vp_h) != [0; 4]
                        } else if let Some(sn) = self.paint.spatial.nodes().get(usize::from(sid)) {
                            let mut win = *inst;
                            win.rect[0] += sn.offset[0];
                            win.rect[1] += sn.offset[1];
                            win.clip = intersect(crate::runtime::paint::spatial::translate_clip(win.clip, sn.offset), sn.clip);
                            win.pixel_bounds(vp_w, vp_h) != [0; 4]
                        } else {
                            true
                        };
                    if on_screen
                        && page_f.is_finite() && page_f >= 0.0 && page_f.fract() == 0.0
                        && inst.uv[0].is_finite() && inst.uv[1].is_finite() && inst.uv[2] > 0.0 && inst.uv[3] > 0.0
                    {
                        visible_quads.push((page_f as usize, [inst.uv[0], inst.uv[1]]));
                    }
                }
                _ => {}
            }
        }
        if layer_depth != 0 { return; }
        let pinned = self.element_shader_pinned_rects();
        self.images.mark_settled_visibility(|page, rect @ [sx, sy, sw, sh]| {
            slot_overlaps_pinned(page, rect, &pinned) || visible_quads.iter().any(|&(p, [u0, v0])| {
                p == page && u0 >= sx as f32 && u0 < (sx + sw) as f32 && v0 >= sy as f32 && v0 < (sy + sh) as f32
            })
        });
    }

    /// Updates already-built `KIND_IMAGE` instance UVs and atlas page indices in place — across
    /// both `self.instances` and any saved retained-layer presenter streams — when
    /// [`ImageAtlas::rest_with_moves`] compacts shelf pages within or across pages, so wake/expose
    /// redraws and retained-layer recompositions before the next `build()` sample cleanly.
    fn remap_compacted_image_uvs(&mut self, moved: &[crate::pixels::RelocatedSlot]) {
        remap_image_uvs_slice(&mut self.instances, moved);
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.remap_saved_instances(
                |instances| {
                    instances
                        .iter()
                        .any(|inst| relocated_image_uv_target(inst, moved).is_some())
                },
                |instances| remap_image_uvs_slice(instances, moved),
            );
        }
    }

    /// Shrinks oversized `Vec<Paragraph>` buffers on mounted `TextLayout::Paragraphs` nodes at
    /// idle rest without altering `Rc` identities, node epochs, `PaintKeep`, or `dirty`.
    fn trim_idle_node_paragraphs(&mut self) {
        for node in &mut self.tree.nodes {
            if !matches!(
                node.text_layout(),
                Some(crate::text::TextLayout::Paragraphs(p)) if p.idle_trim_target().is_some()
            ) {
                continue;
            }
            if let Some(mut layout) = node.take_text_layout() {
                if let crate::text::TextLayout::Paragraphs(ref mut p) = layout {
                    let _ = self.text.trim_idle_paragraph_layout(p);
                }
                node.set_text_layout(Some(layout));
            }
        }
    }
}

fn slot_overlaps_pinned(page: usize, [sx, sy, sw, sh]: [u32; 4], pinned: &[(usize, [f32; 4])]) -> bool {
    pinned.iter().any(|&(p, [u0, v0, uw, vh])| {
        p == page
            && u0.is_finite() && v0.is_finite() && uw > 0.0 && vh > 0.0
            && u0 < (sx + sw) as f32 && (u0 + uw) > sx as f32
            && v0 < (sy + sh) as f32 && (v0 + vh) > sy as f32
    })
}

fn relocated_image_uv_target(
    inst: &Instance,
    moved: &[crate::pixels::RelocatedSlot],
) -> Option<(usize, [f32; 2])> {
    if inst.kind() != Some(crate::render::Kind::Image) {
        return None;
    }
    let page_f = inst.params[0];
    if !page_f.is_finite() || page_f < 0.0 || page_f.fract() != 0.0 {
        return None;
    }
    let page = page_f as usize;
    let [u0, v0, uw, vh] = inst.uv;
    if !u0.is_finite() || !v0.is_finite() || uw <= 0.0 || vh <= 0.0 {
        return None;
    }
    for mv in moved {
        if mv.old_page != page {
            continue;
        }
        let [ox, oy, ow, oh] = mv.old;
        let [nx, ny, _, _] = mv.new;
        if u0 >= ox as f32
            && u0 < (ox + ow) as f32
            && v0 >= oy as f32
            && v0 < (oy + oh) as f32
        {
            return Some((mv.new_page, [nx as f32 - ox as f32, ny as f32 - oy as f32]));
        }
    }
    None
}

fn remap_image_uvs_slice(
    instances: &mut [Instance],
    moved: &[crate::pixels::RelocatedSlot],
) -> bool {
    let mut changed = false;
    for inst in instances {
        if let Some((new_page, [dx, dy])) = relocated_image_uv_target(inst, moved) {
            inst.params[0] = new_page as f32;
            inst.uv[0] += dx;
            inst.uv[1] += dy;
            changed = true;
        }
    }
    changed
}
