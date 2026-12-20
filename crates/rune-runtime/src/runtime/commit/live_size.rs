//! In-place layout-only patching for `El::live_width` and `El::live_height`.
//!
//! When a `Live<f32>` (or smoothed / tween binding) attached via `El::live_width` or
//! `El::live_height` changes during a `Tx::live_only` frame (or from another thread), this pass
//! patches only the bound Taffy node's style and re-runs Taffy, placement, anchored-overlay
//! fitting, incremental text re-breaking, virtual/growth height tracking, and `Scene::land_frame`
//! in place—skipping `view()`, flattening, and `apply()` completely (`0` commits).

use super::*;

#[doc(hidden)] pub mod indices;
#[doc(hidden)] pub mod reflow;
#[doc(hidden)] pub use indices::LiveSizeScratch;
#[doc(hidden)] pub use reflow::{LiveTextReflow, is_fixed_length, outside_baseline_alignment};

/// Upper clamp (logical points) for `El::live_width` and `El::live_height`, keeping `f32`
/// arithmetic accurate even at 4× display scale without overflowing Taffy or pixel snapping.
#[doc(hidden)]
pub use crate::live::MAX_LIVE_SIZE;

fn set_node_style(taffy: &mut LayoutEngine, nodes: &[Node], idx: usize, style: CompactStyle) {
    if let Some(n) = nodes.get(idx) {
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            style,
            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
    }
}

/// Sanitizes a live layout dimension in logical points.
///
/// Non-finite inputs (`NaN`, `±inf`) return `None` so the node keeps its previous valid width or
/// height. Finite values clamp to `0.0..=MAX_LIVE_SIZE` with `-0.0` normalized to `+0.0`.
#[inline]
#[doc(hidden)] pub fn sanitize_live_size(v: f32) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    let c = v.clamp(0.0, MAX_LIVE_SIZE);
    Some(if c == 0.0 { 0.0 } else { c })
}

/// One pending Taffy dimension patch queued by `latch_live` or an active `P_LIVE_W`/`P_LIVE_H`
/// spring step. Keyed by stable `NodeId` so an intervening commit can never patch the wrong node.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct LiveSizePatch {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub is_height: bool,
    /// Logical-point length (`0.0..=MAX_LIVE_SIZE`), or `f32::NAN` to restore `Dimension::auto()`.
    #[doc(hidden)] pub value: f32,
}

impl LiveSizePatch {
    #[inline]
    #[doc(hidden)]
    pub const fn auto(id: NodeId, is_height: bool) -> Self {
        Self {
            id,
            is_height,
            value: f32::NAN,
        }
    }
    #[inline]
    fn dim(self) -> Dimension {
        if self.value.is_nan() {
            Dimension::auto()
        } else {
            length(self.value)
        }
    }
}

/// Outcome of [`RuntimeCore::apply_live_sizes`].
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct LiveSizeResult {
    /// True when at least one Taffy node changed size and an in-place relayout ran.
    #[doc(hidden)] pub relaid_out: bool,
    /// True when a virtual list / grid crossed its mounted window or column count and needs a
    /// follow-up virtual remount / relayout commit in this frame.
    #[doc(hidden)] pub needs_virtual_commit: bool,
    /// True when a view-registered `Cx::layout*` / `memo::layout_size` read moved during the
    /// in-place relayout so `commit.dirty` was set and a follow-up frame must run.
    #[doc(hidden)] pub layout_reads_moved: bool,
}

impl RuntimeCore {
    /// Applies pending unsmoothed/tween `live_width` / `live_height` patches and
    /// `live_text_reflow` updates in place without running `view()`, flattening, or `apply()`.
    #[doc(hidden)] pub fn apply_live_sizes(&mut self, app: &dyn ViewDriver) -> LiveSizeResult {
        if self.frame.live_size_patches.is_empty() && self.frame.live_text_reflows.is_empty() {
            return LiveSizeResult::default();
        }
        let captured_reflow = self.edit.reflow_caret.is_none();
        self.capture_reflow_caret_live();
        let mut patches = std::mem::take(&mut self.frame.live_size_patches);
        let mut reflows = std::mem::take(&mut self.frame.live_text_reflows);
        let mut res = self.run_live_size_patches(app, &patches, &reflows);
        patches.clear();
        reflows.clear();
        self.frame.live_size_patches = patches;
        self.frame.live_text_reflows = reflows;
        if captured_reflow && !res.relaid_out {
            self.edit.reflow_caret = None;
        }
        if res.relaid_out && !self.commit.layout_seen.is_empty() && self.layout_reads_moved() {
            self.commit.dirty = true;
            res.layout_reads_moved = true;
        }
        res
    }

    /// Reads active `P_LIVE_W` / `P_LIVE_H` smoothed spring values after `Scene::frame()` ticks
    /// and applies any changed dimensions in place.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_animated_live_sizes(&mut self, app: &dyn ViewDriver) -> LiveSizeResult {
        if !self.frame.live_size_springs {
            return LiveSizeResult::default();
        }
        let lists = self.node_lists();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut any_running = false;
        for &i in &lists.live {
            let Some(id) = (i < present_len).then(|| self.tree.nodes[i].id) else {
                continue;
            };
            let mut collapse: Option<bool> = None;
            if let Some(cold) = self.tree.nodes[i].cold.get() {
                for b in &cold.live {
                    if b.enter.is_none() {
                        continue;
                    }
                    let (is_height, prop) = match b.property {
                        crate::live::Property::Width => (false, P_LIVE_W),
                        crate::live::Property::Height => (true, P_LIVE_H),
                        _ => continue,
                    };
                    let animating = self.scene.store().is_animating(id, prop);
                    any_running |= animating;
                    if b.is_auto_open() && !animating {
                        self.frame
                            .live_size_patches
                            .push(LiveSizePatch::auto(id, is_height));
                        collapse = Some(false);
                    } else if let Some(v) = self.scene.get(id, prop).and_then(sanitize_live_size) {
                        self.frame.live_size_patches.push(LiveSizePatch {
                            id,
                            is_height,
                            value: v,
                        });
                        if b.is_auto_size() {
                            collapse = Some(true);
                        }
                    }
                }
            }
            if let Some(c) = collapse {
                self.tree.nodes[i].set_collapsing(c);
            }
        }
        self.frame.live_size_springs = any_running;
        self.apply_live_sizes(app)
    }

    /// Debug-mode `Tx::live_only` verification helper: applies pending unsmoothed/tween
    /// `live_width`/`live_height` sources (matching `flatten.rs`'s seeding rule, where in-flight
    /// `enter.is_some()` smoothed bindings keep their previous laid-out length) before
    /// snapshotting `view_print` so a legitimate live-size drag never triggers a false-positive
    /// stale-view warning while real state mutations are still caught.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn sync_live_sizes_for_check(&mut self, app: &dyn ViewDriver) -> bool {
        let lists = self.node_lists();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let clock = self.clock;
        for &i in &lists.live {
            if i >= present_len {
                continue;
            }
            let Some(id) = self.tree.nodes.get(i).map(|n| n.id) else { continue };
            if !self.scene.contains(id) || self.is_exiting(id) {
                continue;
            }
            let n = &mut self.tree.nodes[i];
            if !crate::runtime::selectable::freeze::has_frozen_live_node(&self.edit.selectable.frozen_texts, n)
                && let Some(ex) = n.cold.extra_mut()
                && let Some(tn) = ex.text.as_mut()
                && tn.spec.cold.live_reflow
                && let Some(live) = tn.spec.cold.live.clone()
                && live.is_dirty(ex.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                && let Some((cur, _)) = live.read_mode(&mut ex.cold.rare_mut().live_text_seen)
                && tn.spec.source_text() != &*cur
            {
                tn.spec.replace_content(crate::el::TextStr::from(&*cur));
                tn.spec.remap_inline_boxes_for_live();
                tn.spec.apply_case();
                let cold = &mut *ex.cold;
                if let Some(rare) = cold.rare.get_mut_if_some() {
                    rare.tabular_layout = None;
                }
                cold.elided = None;
                tn.layout = None;
                self.frame.live_text_reflows.push(LiveTextReflow {
                    id: n.id,
                    instant: true,
                    snap_only: false,
                });
            }
            let Some(cold) = n.cold.get() else { continue };
            for b in &cold.live {
                if !b.property.is_layout_size() || b.enter.is_some() {
                    continue;
                }
                let is_height = b.property == crate::live::Property::Height;
                if let Some(v) = sanitize_live_size(b.peek_f32_at(&self.frame.live_clock, clock)) {
                    self.frame.live_size_patches.push(LiveSizePatch { id: n.id, is_height, value: v });
                }
            }
        }
        self.apply_live_sizes(app).relaid_out
    }

    fn run_live_size_patches(
        &mut self,
        app: &dyn ViewDriver,
        patches: &[LiveSizePatch],
        reflows: &[LiveTextReflow],
    ) -> LiveSizeResult {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        if present_len == 0 || self.commit.commits == 0 {
            return LiveSizeResult::default();
        }
        let fits_w = self.host.content_sizing.fits_width();
        let fits_h = self.host.content_sizing.fits_height();

        // Check whether any valid patch changes a node's authored/current Taffy dimension before
        // touching `prev_above_fit` or running layout.
        let mut would_dirty = false;
        for &patch in patches {
            let Some(idx) = self.mounted_live_patch_node(patch, present_len, fits_w, fits_h) else { continue };
            let n = &self.tree.nodes[idx];
            let dim = patch.dim();
            let cur = self
                .commit
                .reuse
                .above_fit_styles
                .iter()
                .find_map(|(i, st)| (*i == idx).then_some(st))
                .unwrap_or_else(|| self.commit.layout.style(n.taffy));
            let same = if patch.is_height { cur.size().height == dim } else { cur.size().width == dim };
            if !same {
                would_dirty = true;
                break;
            }
        }
        let has_live_reflow = reflows.iter().any(|r| !r.snap_only && self.mounted_live_node(r.id, present_len).is_some());
        if !would_dirty && !has_live_reflow {
            for r in reflows.iter().filter(|r| r.snap_only) {
                reflow::snap_reflow_chain(
                    &self.commit.layout,
                    &self.tree.nodes[..present_len], self.tree.geom(&self.commit.layout),
                    &self.tree.node_index,
                    &self.commit.virtuals,
                    &mut self.scene,
                    r.id,
                );
            }
            return LiveSizeResult::default();
        }
        if !would_dirty
            && has_live_reflow
            && self.commit.reuse.above_fit_styles.is_empty()
            && self.commit.virtuals.is_empty()
            && self.commit.virtual_items.is_empty()
            && self.motion.stacks.is_empty()
            && let Some(res) = self.try_reflow_subtree(present_len, reflows)
        {
            return res;
        }

        let content_sizing = self.host.content_sizing;
        let content_limits = (
            self.host.content_limits.0.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
            self.host.content_limits.1.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
        );

        let has_virtual_lists = !self.commit.virtuals.is_empty();
        let has_virtual_items = !self.commit.virtual_items.is_empty();
        let mut has_growth_virtuals = false;
        // Record previous `v.before` per growth-row virtual list by `NodeId` (inline up to 8 lists:
        // zero `String` clones and zero heap allocations on steady live-resize frames).
        let mut prev_before_inline = [(NodeId(0), 0.0f64); 8];
        let mut prev_before_len = 0usize;
        let mut prev_before_extra: Vec<(NodeId, f64)> = Vec::new();
        if has_virtual_lists {
            for (p, v) in &self.commit.virtuals {
                if !v.uses_growth_rows() { continue; }
                has_growth_virtuals = true;
                let Some(&lid) = self.tree.path_ids.get(p.as_str()) else { continue };
                let tb = v.scene_before();
                if prev_before_len < prev_before_inline.len() {
                    prev_before_inline[prev_before_len] = (lid, tb);
                    prev_before_len += 1;
                } else {
                    prev_before_extra.push((lid, tb));
                }
            }
            // Reuse `Measurement::anchor_virtuals` before swapping `self.tree.nodes` out.
            self.light_measurement(app, content_sizing, content_limits).anchor_virtuals();
        }

        let (commit_gen, nodes_gen, live_paint_text_gen, cull_gen) = (
            self.commit.commit_gen(),
            self.tree.nodes_gen(),
            self.frame.live_paint_text_gen,
            self.commit.eager_scroll_cull.mutation_gen(),
        );
        let layout_clean = self.commit.layout.boxes_clean_since_apply() && !self.commit.layout.has_any_box_written();
        let mut scratch = std::mem::take(&mut self.frame.live_size_scratch);
        let prev_reused = scratch.prepare(
            &self.tree.nodes[..present_len],
            self.tree.geom(&self.commit.layout),
            commit_gen,
            nodes_gen,
            layout_clean,
            live_paint_text_gen,
            !self.motion.reflow_widths.is_empty(),
            cull_gen,
        );

        let mut prev_above_fit = std::mem::take(&mut self.commit.reuse.above_fit_styles);
        // Restore authored unclamped styles on fitted anchored overlays *before* patching
        // `live_width`/`live_height`, so a live-sized `anchored_fit` popover keeps its new size.
        for (i, orig) in &prev_above_fit {
            set_node_style(&mut self.commit.layout, &self.tree.nodes[..present_len], *i, orig.clone());
        }

        // Apply the live dimension patches onto the restored Taffy styles.
        for &patch in patches {
            let Some(idx) = self.mounted_live_patch_node(patch, present_len, fits_w, fits_h) else { continue };
            let dim = patch.dim();
            let cur = self.commit.layout.style(self.tree.nodes[idx].taffy);
            if if patch.is_height { cur.size().height == dim } else { cur.size().width == dim } {
                continue;
            }
            let mut style = cur.clone();
            if patch.is_height { style.set_height(dim); } else { style.set_width(dim); }
            set_node_style(&mut self.commit.layout, &self.tree.nodes[..present_len], idx, style);
        }
        for r in reflows {
            if !r.snap_only && let Some(idx) = self.mounted_live_node(r.id, present_len) {
                reflow::mark_dirty_up_to(&mut self.commit.layout, &self.tree.nodes[..present_len], idx, 0);
            }
        }

        let mut preserve_node_index = scratch.collect_indices() && self.tree.node_index.is_synced_len(self.tree.nodes.len());
        let mut taffy = std::mem::replace(&mut self.commit.layout, LayoutEngine::with_capacity(0));
        let mut all_nodes = std::mem::take(&mut self.tree.nodes);

        let (scale, viewport, root_id) = (self.env.scale, self.viewport, all_nodes[0].taffy);
        let orig_root_style = fits_w.then(|| taffy.style(root_id).clone());

        let mut text_epoch = self.text.text_epoch();
        {
            let present = &all_nodes[..present_len];
            let use_indices = scratch.can_use_indices_for_gen(present, commit_gen, nodes_gen);
            indices::reset_aspect_fit_nodes(
                &mut taffy,
                present,
                use_indices.then_some(scratch.aspect_fit_nodes.as_slice()),
            );
            indices::mark_stale_text_dirty(
                &mut taffy,
                present,
                use_indices.then_some(scratch.text_nodes.as_slice()),
                text_epoch,
            );
        }

        let room = Size {
            width: if fits_w { AvailableSpace::MaxContent } else { AvailableSpace::Definite(viewport.0) },
            height: if fits_h { AvailableSpace::MaxContent } else { AvailableSpace::Definite(viewport.1) },
        };
        prev_above_fit.clear();
        let mut above_fit_styles = prev_above_fit;
        let mut needs_virtual_commit = false;

        let reuse_text = scratch.reuse_text_layouts();
        let mut any_kept = false;
        scratch.released_text.clear();
        for attempt in 0..2 {
            let nodes = &mut all_nodes[..present_len];
            let use_indices = scratch.can_use_indices_for_gen(nodes, commit_gen, nodes_gen);
            if !use_indices || scratch.has_trailing {
                indices::measure_trailing_into(&mut taffy, nodes, &self.tree.tables, &self.tree.local_overrides, &mut self.text, scale, &mut scratch.released_text, reuse_text, use_indices.then_some(scratch.trailing_nodes.as_slice()), &mut scratch.trailing_sizes);
            } else { scratch.trailing_sizes.clear(); }
            let text_nodes = use_indices.then_some(scratch.text_nodes.as_slice());
            {
                let _layout_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
                indices::compute_layout(&mut taffy, root_id, room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                for _ in 0..2 {
                    let now_epoch = self.text.text_epoch();
                    if now_epoch == text_epoch { break; }
                    text_epoch = now_epoch;
                    indices::mark_all_text_dirty(&mut taffy, nodes, text_nodes);
                    if !use_indices || scratch.has_trailing {
                        indices::measure_trailing_into(&mut taffy, nodes, &self.tree.tables, &self.tree.local_overrides, &mut self.text, scale, &mut scratch.released_text, reuse_text, use_indices.then_some(scratch.trailing_nodes.as_slice()), &mut scratch.trailing_sizes);
                    } else { scratch.trailing_sizes.clear(); }
                    indices::compute_layout(&mut taffy, root_id, room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                }
                let mut solve_room = room;
                if fits_w
                    && let Some((max_w, _)) = content_limits.1
                    && max_w.is_finite()
                    && max_w > 0.0
                    && taffy.box_layout(root_id).size().width >= max_w - 0.5
                {
                    let mut style = taffy.style(root_id).clone();
                    style.set_width(length(max_w));
                    taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
                    solve_room = Size { width: AvailableSpace::Definite(max_w), ..room };
                    indices::compute_layout(&mut taffy, root_id, solve_room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                }
                if indices::fit_aspect_fit_nodes(&mut taffy, nodes, use_indices.then_some(scratch.aspect_fit_nodes.as_slice())) {
                    indices::compute_layout(&mut taffy, root_id, solve_room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                }
                if !use_indices || scratch.has_auto_line_widgets {
                    for _ in 0..3 {
                        if !indices::measure_auto_line_widgets(&mut taffy, nodes, &self.tree.tables, &self.tree.local_overrides, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, reuse_text) { break; }
                        indices::compute_layout(&mut taffy, root_id, solve_room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                    }
                }
            }
            self.stats.layout_nodes = taffy.last_computed_nodes();
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, nodes);

            above_fit_styles.clear();
            let may_have_fit_above = !use_indices || scratch.has_fit_above;
            let (refit_above, mut next_overrides, mut next_origins) = {
                let mut m = self.light_measurement(app, content_sizing, content_limits);
                m.next_overrides = std::mem::take(&mut scratch.next_overrides);
                m.next_origins = std::mem::take(&mut scratch.next_origins);
                let placed_fit = m.place_in_place(&taffy, nodes, preserve_node_index, &mut scratch.place);
                debug_assert!(!use_indices || placed_fit == scratch.has_fit_above);
                let _ = placed_fit;
                (may_have_fit_above && m.fit_anchored(&mut taffy, nodes, &mut above_fit_styles), m.next_overrides, m.next_origins)
            };
            if refit_above {
                indices::compute_layout(&mut taffy, root_id, room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                if !use_indices || scratch.has_auto_line_widgets {
                    for _ in 0..3 {
                        if !indices::measure_auto_line_widgets(&mut taffy, nodes, &self.tree.tables, &self.tree.local_overrides, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, reuse_text) { break; }
                        indices::compute_layout(&mut taffy, root_id, room, false, nodes, &self.tree.tables, &self.tree.local_overrides, 0..present_len, text_nodes, &mut self.text, scale, &scratch.trailing_sizes, &mut scratch.released_text, &mut scratch.measure, reuse_text);
                    }
                }
                let mut m = self.light_measurement(app, content_sizing, content_limits);
                m.next_overrides = next_overrides;
                m.next_origins = next_origins;
                let _ = m.place_in_place(&taffy, nodes, preserve_node_index, &mut scratch.place);
                next_overrides = m.next_overrides;
                next_origins = m.next_origins;
            }

            // Re-insert any retained exiting nodes past `present_len` only when `node_index` was rebuilt.
            if !preserve_node_index {
                for (i, n) in all_nodes.iter().enumerate().skip(present_len) {
                    self.tree.node_index.insert(n.id, i);
                }
                if scratch.collect_indices() {
                    self.tree.node_index.mark_synced_unscanned(all_nodes.len());
                    preserve_node_index = self.tree.node_index.is_synced_len(all_nodes.len());
                }
            }

            let nodes = &mut all_nodes[..present_len];
            let cur_epoch = self.text.text_epoch();
            let use_indices = scratch.can_use_indices_for_gen(nodes, commit_gen, nodes_gen);
            let allow_fast_text = attempt == 0 && prev_reused && !scratch.prev_had_zero_inline();
            any_kept = indices::relayout_text_nodes(
                &mut taffy, &mut self.text, nodes, &self.tree.tables,
                &self.tree.local_overrides, &mut next_overrides, &mut next_origins, &scratch.prev,
                use_indices.then_some(scratch.text_nodes.as_slice()),
                allow_fast_text, scratch.has_inline,
                reuse_text.then_some(&mut scratch.released_text), cur_epoch, scale,
            );
            #[cfg(any(test, feature = "test-helpers"))]
            if attempt == 0 && std::mem::take(&mut scratch.bump_epoch_once_in_relayout) {
                self.text.invalidate_measurements();
            }

            let mut old_overrides = std::mem::replace(&mut self.tree.local_overrides, next_overrides);
            old_overrides.clear(); scratch.next_overrides = old_overrides;
            if self.tree.root_origins.len() < present_len { self.tree.root_origins.resize(present_len, [0.0; 2]); }
            self.tree.root_origins[..present_len].copy_from_slice(&next_origins[..present_len]);
            scratch.next_origins = next_origins;
            if self.text.text_epoch() == text_epoch || attempt == 1 { break; }
            text_epoch = self.text.text_epoch();
            if let Some(orig) = &orig_root_style {
                taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty());
            }
            for (i, orig) in above_fit_styles.drain(..) {
                set_node_style(&mut taffy, nodes, i, orig);
            }
            #[cfg(any(test, feature = "test-helpers"))]
            {
                scratch.retry_merge_runs += 1;
            }
            indices::reset_aspect_fit_and_mark_text_dirty(
                &mut taffy,
                nodes,
                use_indices.then_some((
                    scratch.aspect_fit_nodes.as_slice(),
                    scratch.text_nodes.as_slice(),
                )),
            );
        }

        if has_virtual_lists || has_virtual_items {
            self.tree.node_index.clear_solve_meta();
            let cur_ov = std::mem::take(&mut self.tree.local_overrides);
            let cur_orig = std::mem::take(&mut self.tree.root_origins);
            let (retry, moved, cur_ov, cur_orig) = { let mut m = self.light_measurement(app, content_sizing, content_limits); m.next_overrides = cur_ov; m.next_origins = cur_orig; (has_virtual_lists && m.measure_virtuals(&all_nodes[..present_len], &taffy, false, None), m.windows_move(&all_nodes[..present_len], &taffy), m.next_overrides, m.next_origins) };
            self.tree.local_overrides = cur_ov;
            self.tree.root_origins = cur_orig;
            if retry || moved { needs_virtual_commit = true; }
        }

        // Sync growth stack row heights, margins and top offsets when rows rewrap during live resize.
        // Only mark `growth_active` when vertical/stack state actually changes (`stack.width` is still
        // updated for subsequent commits' `WidthHold::rewrap`, and is never read by `step_growth_cold`).
        if !self.motion.stacks.is_empty() {
            let multi_stack = self.motion.stacks.len() > 1;
            let mut growth_changed = false;
            for (&cid, stack) in &mut self.motion.stacks {
                let Some(&ci) = self.tree.node_index.get(&cid) else { continue };
                if ci >= present_len { continue; }
                let sg = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides).with_origins(&self.tree.root_origins);
                let ct = sg.target(&all_nodes, ci);
                let ctop = ct[1];
                let width = sg.w(&all_nodes[ci]);
                let resized = (width - stack.width).abs() > 0.01;
                stack.width = width;
                let gap = crate::el::virtual_list::gap_y(taffy.style(all_nodes[ci].taffy));
                if gap != stack.gap { stack.gap = gap; growth_changed = true; }
                if all_nodes[ci].virtual_list() && let Some(v) = self.commit.virtuals.get(all_nodes[ci].path.as_str()) && v.viewport != stack.viewport_height {
                    stack.viewport_height = v.viewport;
                    growth_changed = true;
                }
                let c_inset = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides).inset(&all_nodes[ci]);
                let margin_basis = (width - c_inset[0] - c_inset[2]).max(0.0);
                let mut needs_margins = !stack.margins.is_empty();
                if !needs_margins {
                    let mut prev_y1: Option<f32> = None;
                    for j in ci + 1..present_len {
                        let Some(p) = all_nodes[j].parent() else { break };
                        if p < ci { break; }
                        if p != ci || !all_nodes[j].in_flow() { continue; }
                        let m = CoreStyle::margin(taffy.style(all_nodes[j].taffy));
                        let (mt, mt_auto) = apply::resolve_margin_len(m.top.into_raw(), margin_basis);
                        let (mb, mb_auto) = apply::resolve_margin_len(m.bottom.into_raw(), margin_basis);
                        if mt != 0.0 || mb != 0.0 || mt_auto || mb_auto {
                            needs_margins = true;
                            break;
                        }
                        let jt = sg.target(&all_nodes, j);
                        if let Some(y1) = prev_y1
                            && ((jt[1] - y1) - stack.gap).abs() > 1e-4_f32
                        {
                            needs_margins = true;
                            break;
                        }
                        prev_y1 = Some(jt[3]);
                    }
                }
                if !needs_margins {
                    let mut first_row = None;
                    let mut last_row = None;
                    for j in ci + 1..present_len {
                        let Some(p) = all_nodes[j].parent() else { break };
                        if p < ci { break; }
                        if p != ci || !all_nodes[j].in_flow() { continue; }
                        if first_row.is_none() { first_row = Some(j); }
                        last_row = Some(j);
                        let id = all_nodes[j].id;
                        let jt = sg.target(&all_nodes, j);
                        let (top, h) = (jt[1] - ctop, jt[3] - jt[1]);
                        if stack.tops.insert(id, top).is_none_or(|old| old != top) { growth_changed = true; }
                        if let Some(g) = self.motion.grows.get_mut(&id) && !g.shut() {
                            if (h - g.target).abs() > 1e-4 {
                                if resized || !all_nodes[j].streaming() {
                                    *g = g.restarted(h);
                                    stack.pending_heights.remove(&id);
                                    stack.slides.land(id);
                                } else {
                                    g.retarget(h);
                                }
                                growth_changed = true;
                            } else if !h.is_finite() || (multi_stack && (h - g.target).abs() > 1e-6) {
                                growth_changed = true;
                            }
                        }
                    }
                    let pad_top = first_row.map_or(stack.pad_top, |j| sg.target(&all_nodes, j)[1] - ctop);
                    let pad_bottom = last_row.map_or(ct[3] - ctop - pad_top, |j| ct[3] - sg.target(&all_nodes, j)[3]);
                    if pad_top != stack.pad_top || pad_bottom != stack.pad_bottom {
                        stack.pad_top = pad_top; stack.pad_bottom = pad_bottom; growth_changed = true;
                    }
                    continue;
                }
                scratch.rows.clear();
                for j in ci + 1..present_len {
                    let Some(p) = all_nodes[j].parent() else { break };
                    if p < ci { break; }
                    if p != ci || !all_nodes[j].in_flow() { continue; }
                    scratch.rows.push(j);
                }
                let (pad_top, pad_bottom) = apply::resolve_stack_margins(
                    ci, &scratch.rows, &all_nodes[..present_len],
                    &taffy, sg,
                    stack.gap, stack.pad_top, true, &mut scratch.resolved,
                );
                if pad_top != stack.pad_top || pad_bottom != stack.pad_bottom {
                    stack.pad_top = pad_top; stack.pad_bottom = pad_bottom; growth_changed = true;
                }
                for (k, &j) in scratch.rows.iter().enumerate() {
                    let id = all_nodes[j].id;
                    let jt = sg.target(&all_nodes, j);
                    let (top, h) = (jt[1] - ctop, jt[3] - jt[1]);
                    if stack.tops.insert(id, top).is_none_or(|old| old != top) { growth_changed = true; }
                    let mut snapped = false;
                    if let Some(g) = self.motion.grows.get_mut(&id) && !g.shut() {
                        if (h - g.target).abs() > 1e-4 {
                            if resized || !all_nodes[j].streaming() {
                                *g = g.restarted(h);
                                stack.pending_heights.remove(&id);
                                stack.slides.land(id);
                                snapped = true;
                            } else {
                                g.retarget(h);
                            }
                            growth_changed = true;
                        } else if !h.is_finite() || (multi_stack && (h - g.target).abs() > 1e-6) {
                            growth_changed = true;
                        }
                    }
                    let (mt, mb) = scratch.resolved.get(k).copied().unwrap_or((0.0, 0.0));
                    if mt == 0.0 && mb == 0.0 {
                        if !stack.margins.is_empty() && stack.margins.remove(&id).is_some() {
                            growth_changed = true;
                        }
                    } else {
                        let row_margin = if snapped {
                            RowMargin::settled(mt, mb)
                        } else if !stack.margins.is_empty()
                            && let Some(prev) = stack.margins.get(&id).copied()
                            && prev.scale_ref_h > 1e-4
                            && let Some(g) = self.motion.grows.get(&id)
                            && g.h < prev.scale_ref_h - 1e-4
                            && (g.moving() || stack.pending_heights.contains_key(&id))
                        {
                            RowMargin::scaling(mt, mb, prev.start_top, prev.start_bottom, prev.start_h, prev.scale_ref_h)
                        } else {
                            RowMargin::settled(mt, mb)
                        };
                        if stack.margins.insert(id, row_margin) != Some(row_margin) {
                            growth_changed = true;
                        }
                    }
                }
            }
            if growth_changed { self.motion.mark_growth_active(); }
        }

        let use_indices = scratch.can_use_indices_for_gen(&all_nodes[..present_len], commit_gen, nodes_gen);
        let final_geom = types::NodeGeom::curr(&taffy, &self.tree.local_overrides, &self.tree.exiting_boxes, &self.tree.hidden_boxes, &self.tree.root_origins);
        // Land bottom-follow slack before the frame-sync pass updates `scratch.prev` in place.
        indices::land_moved_scroll_slack(&all_nodes[..present_len], final_geom, &scratch.prev, use_indices.then_some(scratch.scroll_nodes.as_slice()), &mut self.scroll.scrolls, viewport);

        // Sync only changed node frames (and direct children of growth-row virtual lists whose
        // `before` spacer shifted) so unrelated in-flight frame springs stay untouched.
        let animate_reflow = !would_dirty && has_live_reflow && reflows.iter().any(|r| !r.instant) && !self.reduced_motion && !self.settled;
        let update_prev = use_indices;
        let force_prev_update = !prev_reused || !taffy.boxes_clean_since_apply() || scratch.prev_had_zero_inline();
        let (mut next_has_zero_inline, mut any_rect_changed) = (false, false);
        let mut last_vp: (usize, Option<(&crate::el::virtual_list::VirtualList, bool)>) = (usize::MAX, None);
        for i in 0..present_len {
            let n = &all_nodes[i];
            if update_prev && scratch.has_inline && n.geom_flags.is_zero_box() && !n.deferred_offscreen() {
                next_has_zero_inline = true;
            }
            if n.has_live_rect() {
                if update_prev { scratch.prev[i] = indices::read_local_inset(final_geom, &all_nodes, n); }
                continue;
            }
            let nl = final_geom.local_of(&all_nodes, n);
            let mut scene_rect = nl;
            let mut before_changed = false;
            if has_growth_virtuals && let Some(p) = n.parent() {
                if all_nodes[p].virtual_list() {
                    if last_vp.0 != p {
                        last_vp = (p, indices::lookup_growth_virtual(&all_nodes[p], &self.commit.virtuals, &prev_before_inline[..prev_before_len], &prev_before_extra));
                    }
                    if let Some((v, changed)) = last_vp.1 {
                        scene_rect.y = v.scene_y(scene_rect.y);
                        before_changed = changed;
                    }
                } else {
                    debug_assert!(self.commit.virtuals.get(all_nodes[p].path.as_str()).is_none(), "commit.virtuals entry on non-virtual node {p}");
                }
            }
            let prev_rect = scratch.prev[i].0;
            if nl != prev_rect || before_changed {
                any_rect_changed = true;
                if animate_reflow {
                    let anim = reflow::reflow_frame_anim(&all_nodes[..present_len], &self.tree.tables, i, &self.commit.virtuals, &self.scene, scene_rect);
                    self.scene.set_frame(n.id, scene_rect, anim);
                } else {
                    self.scene.land_frame(n.id, scene_rect);
                }
            }
            if update_prev && (force_prev_update || !types::rect_bits_eq(nl, prev_rect) || !n.geom_flags.is_empty() || taffy.is_box_written(n.taffy)) {
                scratch.prev[i] = (nl, final_geom.inset(n));
            }
        }
        if !animate_reflow {
            for r in reflows.iter().filter(|r| r.instant) {
                reflow::snap_reflow_chain(&taffy, &all_nodes[..present_len], final_geom, &self.tree.node_index, &self.commit.virtuals, &mut self.scene, r.id);
            }
        }

        let root_size = final_geom.size(&all_nodes[0]);
        taffy.clear_box_written(); self.tree.nodes = all_nodes;
        self.commit.layout = taffy;
        self.commit.reuse.above_fit_styles = above_fit_styles;
        scratch.end_pass(use_indices, update_prev, live_paint_text_gen, !self.motion.reflow_widths.is_empty(), next_has_zero_inline, cull_gen);
        self.frame.live_size_scratch = scratch;

        if content_sizing.fits_any() {
            self.fit_window(root_size, &Tx::default(), false);
        }
        if any_kept {
            self.text.touch_kept_layouts();
        }
        // Advance text cache generation so consecutive 1 px drag frames can re-break wrapped text
        // in place and stay within the stale cache byte budget.
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        // Notify AccessKit, idle-paint stamp, and `El::cache()` layers of updated layout geometry
        // via `live_layout_gen` without bumping `live_text_gen` (which stays reserved for genuine
        // `LiveText` / `RangeValue` string mutations).
        let relaid_out = would_dirty || any_rect_changed;
        if relaid_out {
            self.frame.live_layout_gen = self.frame.live_layout_gen.wrapping_add(1);
        }

        LiveSizeResult { relaid_out, needs_virtual_commit, layout_reads_moved: false }
    }

    #[inline]
    fn mounted_live_node(&self, id: NodeId, present_len: usize) -> Option<usize> {
        let &idx = self.tree.node_index.get(&id)?;
        (idx < present_len
            && self.tree.nodes[idx].id == id
            && self.scene.contains(id)
            && !self.is_exiting(id)
            && self.commit.layout.mounted_node_index(id.0) == Some(idx))
        .then_some(idx)
    }

    #[inline]
    fn mounted_live_patch_node(&self, patch: LiveSizePatch, present_len: usize, fits_w: bool, fits_h: bool) -> Option<usize> {
        let idx = self.mounted_live_node(patch.id, present_len)?;
        (idx != 0 || if patch.is_height { fits_h } else { fits_w }).then_some(idx)
    }

    /// Zero-allocation `Measurement` view used only for `anchor_virtuals`, `place`, `fit_anchored`,
    /// `measure_virtuals`, and `windows_move` during in-place live resizing.
    #[inline]
    fn light_measurement<'a>(
        &'a mut self,
        app: &'a dyn ViewDriver,
        content_sizing: crate::ContentSizing,
        content_limits: crate::overlay::sizing::SizeLimits,
    ) -> Measurement<'a> {
        self.build_measurement(measure::MeasureMode::Light { app, content_sizing, content_limits }).0
    }
}
