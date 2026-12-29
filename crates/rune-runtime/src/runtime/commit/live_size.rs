//! In-place layout-only patching for `El::live_width` and `El::live_height`.
//!
//! When a `Live<f32>` (or smoothed / tween binding) attached via `El::live_width` or
//! `El::live_height` changes during a `Tx::live_only` frame (or from another thread), this pass
//! patches only the bound Taffy node's style and re-runs Taffy, placement, anchored-overlay
//! fitting, incremental text re-breaking, virtual/growth height tracking, and `Scene::land_frame`
//! in place—skipping `view()`, flattening, and `apply()` completely (`0` commits).

use super::*;

mod cold;
#[doc(hidden)] pub mod indices;
#[doc(hidden)] pub mod reflow;
#[doc(hidden)] pub use indices::LiveSizeScratch;
#[doc(hidden)] pub use reflow::{LiveTextReflow, is_fixed_length, outside_baseline_alignment};

/// Upper clamp (logical points) for `El::live_width` and `El::live_height`, keeping `f32`
/// arithmetic accurate even at 4× display scale without overflowing Taffy or pixel snapping.
#[doc(hidden)]
pub use crate::live::MAX_LIVE_SIZE;

struct SolveEnv<'a> {
    taffy: &'a mut LayoutEngine,
    scratch: &'a mut LiveSizeScratch,
    root_slot: usize,
    root_id: SlotId,
    use_indices: bool,
    reuse_text: bool,
}

#[inline]
pub(super) fn is_center_clamped(taffy: &LayoutEngine, n: &Node) -> bool {
    taffy.style(n.taffy).align_self() == Some(rune_layout::prelude::AlignItems::CENTER_CLAMPED)
}

#[inline]
fn inner_span_x(w: f32, inset: [f32; 4]) -> (f32, f32, f32) {
    let pl = inset[0];
    let inner_w = (w - pl - inset[2]).max(0.0);
    (pl, inner_w, pl + 0.5 * inner_w)
}

/// Rebases a `CENTER_CLAMPED` child's stored/in-flight horizontal frame by its parent's inner
/// center delta `dcx` (so centered and prose-spine-nudged children ride parent width changes with
/// zero lag and spring only their own offset/width changes), then clamps the drawn border box
/// inside `[pl, pl + inner_w]`.
#[cold]
#[inline(never)]
pub(super) fn rebase_and_clamp_center_x(
    scene: &mut Scene,
    id: NodeId,
    dcx: f32,
    pl: f32,
    inner_w: f32,
    scene_rect: MRect,
) {
    let Some(drawn) = scene.get(id, prop::FRAME) else { return };
    let animating = scene.store().is_animating(id, prop::FRAME);
    let max_x = pl + (inner_w - drawn.w).max(0.0);
    let mut next_x = (drawn.x + dcx).clamp(pl, max_x);
    if !animating && (next_x - scene_rect.x).abs() < 1e-3 && (drawn.w - scene_rect.w).abs() < 1e-3 {
        next_x = scene_rect.x;
    }
    let dx = next_x - drawn.x;
    if dx.abs() > 1e-4 || (!animating && dx != 0.0) {
        scene.translate_frame_x(id, dx);
    }
}

impl RuntimeCore {
    /// Commit-time counterpart to the `live_size` `CENTER_CLAMPED` rebase and edge clamp.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rebase_center_clamped_in_apply(
        &mut self,
        id: NodeId,
        parent: usize,
        old: Option<usize>,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        scene_rect: MRect,
    ) {
        let pn = self.tree.node(parent);
        if !taffy.style(pn.taffy).flex_direction().is_column() {
            return;
        }
        let curr_g = types::NodeGeom::curr(taffy, &self.tree.local_overrides, &self.tree.exiting_boxes, &[], &self.tree.root_origins);
        let curr_pw = curr_g.size(pn).0;
        let (pl, inner_w, curr_cx) = inner_span_x(curr_pw, curr_g.inset(pn));
        let parent_w_animating = self.scene.store().is_animating(pn.id, prop::FRAME)
            && self.scene.get(pn.id, prop::FRAME).is_some_and(|r| (r.w - curr_pw).abs() > 0.5);
        let mut dcx = 0.0;
        if !parent_w_animating
            && let Some(o) = old
        {
            let old_view = self.tree.old_tree_view(old_scratch, undo);
            if let Some(on) = old_view.old_node(o)
                && let Some(op) = on.parent().and_then(|pi| old_view.old_node(pi))
                && op.id == pn.id
            {
                let prev_g = self.tree.prev_geom(taffy);
                let (_, _, prev_cx) = inner_span_x(prev_g.size_old(&old_view, op).0, prev_g.inset(op));
                dcx = curr_cx - prev_cx;
            }
        }
        rebase_and_clamp_center_x(&mut self.scene, id, dcx, pl, inner_w, scene_rect);
    }
}

fn set_node_style(taffy: &mut LayoutEngine, tree: &types::TreeState, idx: usize, style: CompactStyle) {
    if tree.is_present(idx) {
        let n = tree.node(idx);
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            style,
            std::iter::successors(n.parent().filter(|&p| tree.is_present(p)), |&p| {
                tree.parent_of(p).filter(|&q| tree.is_present(q))
            })
            .map(|p| tree.node(p).taffy),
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
        if res.relaid_out && !self.commit.layout_seen.is_empty() {
            if !self.layout_feedback_open() && self.layout_reads_moved_peek() {
                self.commit.step_feedback(layout_read::FeedbackEvent::Reopened);
            }
            if self.layout_reads_moved() {
                self.commit.dirty = true;
                res.layout_reads_moved = true;
            }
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
        let mut any_running = false;
        for &i in &lists.live {
            if !self.tree.is_present(i) {
                continue;
            }
            let id = self.tree.node(i).id;
            let mut collapse: Option<bool> = None;
            if let Some(cold) = self.tree.node(i).cold.get() {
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
                    } else if let Some(v) = self.scene_get_at(i, id, prop).and_then(sanitize_live_size) {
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
                let n = self.tree.node_mut(i);
                if n.collapsing() != c {
                    n.set_collapsing(c);
                    n.epoch = crate::runtime::paint::state::next_epoch();
                }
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
        let clock = self.clock;
        for &i in &lists.live {
            if !self.tree.is_present(i) {
                continue;
            }
            let id = self.tree.node(i).id;
            if !self.scene_contains_at(i, id) || self.is_exiting(id) {
                continue;
            }
            let n = self.tree.node_mut(i);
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
        let Some(root_slot) = self.tree.root_slot().filter(|&r| self.tree.is_present(r)) else {
            return LiveSizeResult::default();
        };
        if self.tree.present_count() == 0 || self.commit.commits == 0 {
            return LiveSizeResult::default();
        }
        if !self.tree.topo_is_synced() {
            self.tree.sync_topo();
        }
        self.tree.ensure_origins();
        let fits_w = self.host.content_sizing.fits_width();
        let fits_h = self.host.content_sizing.fits_height();

        // Check whether any valid patch changes a node's authored/current Taffy dimension before
        // touching `prev_above_fit` or running layout.
        let mut would_dirty = false;
        for &patch in patches {
            let Some(idx) = self.mounted_live_patch_node(patch, fits_w, fits_h) else { continue };
            let n = self.tree.node(idx);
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
        let has_live_reflow = reflows.iter().any(|r| !r.snap_only && self.mounted_live_node(r.id).is_some());
        if !would_dirty && !has_live_reflow {
            let geom = self.tree.geom(&self.commit.layout);
            for r in reflows.iter().filter(|r| r.snap_only) {
                reflow::snap_reflow_chain(
                    &self.commit.layout,
                    &self.tree,
                    geom,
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
            && let Some(res) = self.try_reflow_subtree(reflows)
        {
            return res;
        }

        let content_sizing = self.host.content_sizing;
        let content_limits = (
            self.host.content_limits.0.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
            self.host.content_limits.1.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
        );

        let sizing = (content_sizing, content_limits);
        let has_virtual_lists = !self.commit.virtuals.is_empty();
        let has_virtual_items = !self.commit.virtual_items.is_empty();
        // Record previous `v.before` per growth-row virtual list by `NodeId` (inline up to 8 lists:
        // zero `String` clones and zero heap allocations on steady live-resize frames).
        let mut prev_before_inline = [(NodeId(0), 0.0f64); 8];
        let mut prev_before_len = 0usize;
        let mut prev_before_extra: Vec<(NodeId, f64)> = Vec::new();
        let has_growth_virtuals = has_virtual_lists
            && self.capture_growth_virtuals(app, sizing, &mut prev_before_inline, &mut prev_before_len, &mut prev_before_extra);

        let (commit_gen, nodes_gen, live_paint_text_gen, cull_gen) = (
            self.commit.commit_gen(),
            self.tree.nodes_gen(),
            self.frame.live_paint_text_gen,
            self.commit.eager_scroll_cull.mutation_gen(),
        );
        let layout_clean = self.commit.layout.boxes_clean_since_apply() && !self.commit.layout.has_any_box_written();
        let mut scratch = std::mem::take(&mut self.frame.live_size_scratch);
        let prev_reused = scratch.prepare(
            &self.tree,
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
        if !prev_above_fit.is_empty() {
            cold::restore_above_fit_styles(&mut self.commit.layout, &self.tree, &prev_above_fit);
        }

        // Apply the live dimension patches onto the restored Taffy styles.
        for &patch in patches {
            let Some(idx) = self.mounted_live_patch_node(patch, fits_w, fits_h) else { continue };
            let dim = patch.dim();
            let cur = self.commit.layout.style(self.tree.node(idx).taffy);
            if if patch.is_height { cur.size().height == dim } else { cur.size().width == dim } {
                continue;
            }
            let mut style = cur.clone();
            if patch.is_height { style.set_height(dim); } else { style.set_width(dim); }
            set_node_style(&mut self.commit.layout, &self.tree, idx, style);
        }
        for r in reflows {
            if !r.snap_only && let Some(idx) = self.mounted_live_node(r.id) {
                reflow::mark_dirty_up_to(&mut self.commit.layout, &self.tree, idx, root_slot);
            }
        }

        let mut taffy = std::mem::replace(&mut self.commit.layout, LayoutEngine::with_capacity(0));
        let (scale, viewport, root_id) = (self.env.scale, self.viewport, self.tree.node(root_slot).taffy);
        let orig_root_style = fits_w.then(|| taffy.style(root_id).clone());

        let mut text_epoch = self.text.text_epoch();
        {
            let use_indices = scratch.can_use_indices_for_gen(&self.tree, commit_gen, nodes_gen);
            indices::reset_aspect_fit_nodes(
                &mut taffy,
                &self.tree,
                use_indices.then_some(scratch.aspect_fit_nodes.as_slice()),
            );
            indices::mark_stale_text_dirty(
                &mut taffy,
                &self.tree,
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
            let use_indices = scratch.can_use_indices_for_gen(&self.tree, commit_gen, nodes_gen);
            {
                let mut env = SolveEnv { taffy: &mut taffy, scratch: &mut scratch, root_slot, root_id, use_indices, reuse_text };
                self.measure_live_trailing(&mut env);
                let _layout_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
                self.solve_live_layout(&mut env, room);
                if self.text.text_epoch() != text_epoch {
                    self.retry_text_epoch(&mut env, room, &mut text_epoch);
                }
                let solve_room = if fits_w { self.clamp_content_width(&mut env, room, content_limits.1) } else { room };
                if indices::fit_aspect_fit_nodes(env.taffy, &self.tree, env.use_indices.then_some(env.scratch.aspect_fit_nodes.as_slice())) {
                    self.solve_live_layout(&mut env, solve_room);
                }
                if !env.use_indices || env.scratch.has_auto_line_widgets {
                    self.run_auto_line_widgets(&mut env, solve_room);
                }
            }
            self.stats.layout_nodes = taffy.last_computed_nodes();
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, &self.tree);

            let allow_fast_text = attempt == 0 && prev_reused && !scratch.prev_had_zero_inline();
            if allow_fast_text && !self.tree.local_overrides.is_empty() {
                scratch.next_overrides.clone_from(&self.tree.local_overrides);
            } else {
                scratch.next_overrides.clear();
            }

            above_fit_styles.clear();
            let may_have_fit_above = !use_indices || scratch.has_fit_above;
            let refit_above = {
                let mut m = self.light_measurement(app, sizing.0, sizing.1);
                m.place(&taffy);
                may_have_fit_above && m.fit_anchored(&mut taffy, &mut above_fit_styles)
            };
            if refit_above {
                let mut env = SolveEnv { taffy: &mut taffy, scratch: &mut scratch, root_slot, root_id, use_indices, reuse_text };
                self.refit_anchored_above(app, &mut env, room, sizing);
            }
            if self.tree.has_exiting() && self.tree.node_index.len() < self.tree.live_len() {
                for k in 0..self.tree.exiting_count() {
                    let s = self.tree.exiting_slots_slice()[k];
                    let id = self.tree.node(s).id;
                    self.tree.node_index.insert(id, s);
                }
            }
            self.tree.ensure_origins();

            let cur_epoch = self.text.text_epoch();
            let use_indices = scratch.can_use_indices_for_gen(&self.tree, commit_gen, nodes_gen);
            any_kept = indices::relayout_text_nodes(
                &mut taffy, &mut self.text, &mut self.tree, &scratch.next_overrides, &scratch.prev,
                use_indices.then_some(scratch.text_nodes.as_slice()),
                allow_fast_text, scratch.has_inline,
                reuse_text.then_some(&mut scratch.released_text), cur_epoch, scale,
            );
            #[cfg(any(test, feature = "test-helpers"))]
            if attempt == 0 && std::mem::take(&mut scratch.bump_epoch_once_in_relayout) {
                self.text.invalidate_measurements();
            }
            if self.text.text_epoch() == text_epoch || attempt == 1 { break; }
            text_epoch = self.text.text_epoch();
            #[cfg(any(test, feature = "test-helpers"))]
            { scratch.retry_merge_runs += 1; }
            cold::reset_for_epoch_retry(
                &mut taffy, &self.tree, root_id, orig_root_style.as_ref(), &mut above_fit_styles,
                use_indices.then_some((scratch.aspect_fit_nodes.as_slice(), scratch.text_nodes.as_slice())),
            );
        }

        if has_virtual_lists || has_virtual_items {
            needs_virtual_commit |= self.sync_virtual_windows(app, &taffy, sizing, has_virtual_lists);
        }
        if !self.motion.stacks.is_empty() {
            self.sync_growth_stacks(&taffy, &mut scratch);
        }

        let use_indices = scratch.can_use_indices_for_gen(&self.tree, commit_gen, nodes_gen);
        let final_geom = types::NodeGeom::curr(&taffy, &self.tree.local_overrides, &self.tree.exiting_boxes, &self.tree.hidden_boxes, &self.tree.root_origins);
        // Land bottom-follow slack before the frame-sync pass updates `scratch.prev` in place.
        indices::land_moved_scroll_slack(&self.tree, final_geom, &scratch.prev, use_indices.then_some(scratch.scroll_nodes.as_slice()), &mut self.scroll.scrolls, viewport);

        // Sync only changed node frames (and direct children of growth-row virtual lists whose
        // `before` spacer shifted) so unrelated in-flight frame springs stay untouched.
        let animate_reflow = !would_dirty && has_live_reflow && reflows.iter().any(|r| !r.instant) && !self.reduced_motion && !self.settled;
        let update_prev = use_indices;
        let force_prev_update = !prev_reused || !taffy.boxes_clean_since_apply() || scratch.prev_had_zero_inline();
        let (mut next_has_zero_inline, mut any_rect_changed) = (false, false);
        let mut last_vp: (usize, Option<(&crate::el::virtual_list::VirtualList, bool)>) = (usize::MAX, None);
        let mut to_mount_frames: Vec<(usize, NodeId, MRect, MRect, Option<LayoutAnim>)> = Vec::new();
        let has_active_tracks = self.scene.store().active_len() > 0;
        let mut prev_parent_cx: Vec<(usize, f32)> = Vec::new();
        let slots = self.tree.slots_slice();
        for (i, n) in self.tree.walk_present_nodes() {
            if update_prev && scratch.has_inline && n.geom_flags.is_zero_box() && !n.deferred_offscreen() {
                next_has_zero_inline = true;
            }
            if n.has_live_rect() {
                if update_prev { scratch.prev[i] = indices::read_local_inset(final_geom, slots, n); }
                continue;
            }
            let nl = final_geom.local_of(slots, n);
            let mut scene_rect = nl;
            let mut before_changed = false;
            if has_growth_virtuals && let Some(p) = n.parent() {
                if slots[p].virtual_list() {
                    if last_vp.0 != p {
                        last_vp = (p, indices::lookup_growth_virtual(&slots[p], &self.commit.virtuals, &prev_before_inline[..prev_before_len], &prev_before_extra));
                    }
                    if let Some((v, changed)) = last_vp.1 {
                        scene_rect.y = v.scene_y(scene_rect.y);
                        before_changed = changed;
                    }
                } else {
                    debug_assert!(self.commit.virtuals.get(slots[p].path.as_str()).is_none(), "commit.virtuals entry on non-virtual node {p}");
                }
            }
            let prev_rect = scratch.prev[i].0;
            let parent_cx_moved = !prev_parent_cx.is_empty()
                && !self.tree.is_implicit_static(i)
                && is_center_clamped(&taffy, n)
                && self.scene.store().is_animating(n.id, prop::FRAME)
                && n.parent().is_some_and(|p| prev_parent_cx.iter().rev().any(|&(s, _)| s == p));
            if nl != prev_rect || before_changed || parent_cx_moved {
                any_rect_changed = true;
                let nid = n.id;
                if animate_reflow {
                    let anim = reflow::reflow_frame_anim(&self.tree, i, &self.commit.virtuals, &self.scene, scene_rect);
                    if self.tree.is_implicit_static(i) {
                        to_mount_frames.push((i, nid, prev_rect, scene_rect, Some(anim)));
                    } else {
                        self.scene.set_frame(nid, scene_rect, anim);
                    }
                } else if self.tree.is_implicit_static(i) {
                    if scene_rect == nl {
                        crate::runtime::hooks::paint::record_moved_one(&mut self.paint, nid);
                        if nl.x.to_bits() != prev_rect.x.to_bits() || nl.y.to_bits() != prev_rect.y.to_bits() {
                            crate::runtime::hooks::paint::record_origin_moved_one(&mut self.paint, nid);
                        }
                    } else {
                        to_mount_frames.push((i, nid, prev_rect, scene_rect, None));
                    }
                } else if !self.reduced_motion
                    && !self.settled
                    && !n.instant_changes()
                    && self.scene.store().is_animating(nid, prop::FRAME)
                    && !patches.iter().any(|p| p.id == nid)
                {
                    if let Some(p) = n.parent()
                        && is_center_clamped(&taffy, n)
                        && taffy.style(slots[p].taffy).flex_direction().is_column()
                    {
                        let pn = &slots[p];
                        let (pl, inner_w, curr_cx) = inner_span_x(final_geom.size(pn).0, final_geom.inset(pn));
                        let prev_cx = prev_parent_cx
                            .iter()
                            .rev()
                            .find(|&&(s, _)| s == p)
                            .map_or_else(|| inner_span_x(scratch.prev[p].0.w, scratch.prev[p].1).2, |&(_, cx)| cx);
                        rebase_and_clamp_center_x(&mut self.scene, nid, curr_cx - prev_cx, pl, inner_w, scene_rect);
                    }
                    let anim_x: rune_motion::Anim = n
                        .frame_motion()
                        .unwrap_or_else(|| self.tree.tables.node_motion(n).into());
                    self.scene.set_frame(nid, scene_rect, LayoutAnim::axes(anim_x, rune_motion::Anim::INSTANT));
                } else {
                    self.scene.land_frame(nid, scene_rect);
                }
            }
            if update_prev && (force_prev_update || !types::rect_bits_eq(nl, prev_rect) || !n.geom_flags.is_empty() || taffy.is_box_written(n.taffy)) {
                let new_ins = final_geom.inset(n);
                if has_active_tracks && self.tree.first_present_child(i).is_some() {
                    let prev_ins = scratch.prev[i].1;
                    if nl.w.to_bits() != prev_rect.w.to_bits()
                        || prev_ins[0].to_bits() != new_ins[0].to_bits()
                        || prev_ins[2].to_bits() != new_ins[2].to_bits()
                    {
                        prev_parent_cx.push((i, inner_span_x(prev_rect.w, prev_ins).2));
                    }
                }
                scratch.prev[i] = (nl, new_ins);
            }
        }
        for (i, nid, prev_rect, scene_rect, anim) in to_mount_frames {
            scene_access::ensure_scene_mounted_with_rect(&mut self.tree, &taffy, &mut self.scene, i, prev_rect);
            match anim {
                Some(a) => self.scene.set_frame(nid, scene_rect, a),
                None => self.scene.land_frame(nid, scene_rect),
            }
        }
        let final_geom = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides);
        if !animate_reflow {
            for r in reflows.iter().filter(|r| r.instant) {
                reflow::snap_reflow_chain(&taffy, &self.tree, final_geom, &self.commit.virtuals, &mut self.scene, r.id);
            }
        }

        let root_size = final_geom.size(self.tree.node(root_slot));
        taffy.clear_box_written();
        self.commit.layout = taffy;
        self.commit.reuse.above_fit_styles = above_fit_styles;
        scratch.end_pass(use_indices, update_prev, live_paint_text_gen, !self.motion.reflow_widths.is_empty(), next_has_zero_inline, cull_gen);
        self.frame.live_size_scratch = scratch;

        if content_sizing.fits_any() {
            self.fit_window_content(root_size);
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
    fn mounted_live_node(&self, id: NodeId) -> Option<usize> {
        let idx = self.tree.node_index.get(&id)?;
        (self.tree.is_present(idx)
            && self.tree.node(idx).id == id
            && self.scene_contains_at(idx, id)
            && !self.is_exiting(id)
            && self.commit.layout.mounted_node_index(id.0) == Some(idx))
        .then_some(idx)
    }

    #[inline]
    fn mounted_live_patch_node(&self, patch: LiveSizePatch, fits_w: bool, fits_h: bool) -> Option<usize> {
        let idx = self.mounted_live_node(patch.id)?;
        (Some(idx) != self.tree.root_slot() || if patch.is_height { fits_h } else { fits_w }).then_some(idx)
    }

    #[inline(never)]
    fn solve_live_layout(&mut self, env: &mut SolveEnv<'_>, room: Size<AvailableSpace>) {
        let text_nodes = env.use_indices.then_some(env.scratch.text_nodes.as_slice());
        indices::compute_layout(
            env.taffy, env.root_id, room, false, &mut self.tree, Some(env.root_slot),
            text_nodes, &mut self.text, self.env.scale, &env.scratch.trailing_sizes,
            &mut env.scratch.released_text, &mut env.scratch.measure, env.reuse_text,
        );
    }

    #[inline(never)]
    fn measure_live_trailing(&mut self, env: &mut SolveEnv<'_>) {
        if !env.use_indices || env.scratch.has_trailing {
            let trailing = env.use_indices.then_some(env.scratch.trailing_nodes.as_slice());
            indices::measure_trailing_into(
                env.taffy, &mut self.tree, &mut self.text, self.env.scale,
                &mut env.scratch.released_text, env.reuse_text, trailing,
                &mut env.scratch.trailing_sizes,
            );
        } else {
            env.scratch.trailing_sizes.clear();
        }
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
