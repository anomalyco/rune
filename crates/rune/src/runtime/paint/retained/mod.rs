//! Paint-time capture, automatic Phase 1 eligibility detection, off-screen/scrolled-off culling
//! expansion, and zero-rebuild presenter re-composition for [`crate::El::retained_layer`].

use std::sync::Arc;

use rune_paint::{Kind, NO_CLIP};

use super::content::clip::trim_round_mask;
use super::state::PaintState;
use crate::present::{
    CapturedLayer, LayerTraits, OpenRetainedCapture, PresentBridge, PresentRect,
    RetainedLayerContent, RetainedTargetBinding, TargetId, glyph_pages_mask, hash_retained_content,
    instances_bytes_eq,
};
use crate::runtime::RuntimeCore;
use crate::runtime::rect::intersect;

#[cfg(test)]
mod auto_pose_tests;
mod chrome;
#[cfg(test)]
mod chrome_tests;
mod coverage;
#[cfg(test)]
mod coverage_tests;
mod drawn_rects;
mod fallback;
pub(in crate::runtime::paint) mod keep;
#[cfg(test)]
mod keep_tests;
mod passthrough;
mod pose;
#[cfg(test)]
mod pose_focus_hold_tests;
#[cfg(test)]
mod side_table_tests;
#[cfg(test)]
mod sticky_pose_tests;
#[cfg(test)]
mod timeline_pose_tests;
mod touch_pose;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod virtual_pose_gpu_tests;
#[cfg(test)]
mod virtual_pose_tests;
mod virtual_window;
mod wheel_pose;
#[cfg(test)]
mod wheel_pose_tests;

pub(in crate::runtime::paint) use fallback::BakedRetainedFallback;
#[cfg(test)]
pub(in crate::runtime::paint) use fallback::repack_fade_for_clip;

/// Arguments passed from `RuntimeCore::build` when evaluating a node carrying `El::retained_layer`.
#[derive(Clone, Copy)]
pub(in crate::runtime::paint) struct RetainedOpenArgs {
    pub(in crate::runtime::paint) node_index: usize,
    pub(in crate::runtime::paint) scale: f32,
    pub(in crate::runtime::paint) r_px: [f32; 4],
    pub(in crate::runtime::paint) r_exact: [f32; 4],
    pub(in crate::runtime::paint) clip_px: [f32; 4],
    pub(in crate::runtime::paint) fade: [f32; 4],
    pub(in crate::runtime::paint) fade_origin: [f32; 4],
    pub(in crate::runtime::paint) parent_rigid: [f32; 2],
    pub(in crate::runtime::paint) has_rounded_clip: bool,
    pub(in crate::runtime::paint) is_turned: bool,
    pub(in crate::runtime::paint) in_cache: bool,
    pub(in crate::runtime::paint) blur: f32,
    pub(in crate::runtime::paint) lifted: bool,
    pub(in crate::runtime::paint) isolate: bool,
    pub(in crate::runtime::paint) layer_depth: usize,
}

impl PaintState {
    /// Returns `true` when the lazy independent presentation bridge has been allocated.
    #[inline]
    pub(crate) fn has_presenter(&self) -> bool {
        self.present.is_some()
    }

    /// Returns `true` while any eligible retained layer (or manual patch session) is live.
    #[inline]
    pub(crate) fn has_active_retained_layers(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(PresentBridge::has_active_layers)
    }

    /// Returns `true` while retained presentation is animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    pub(crate) fn has_busy_retained_layers(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(PresentBridge::has_busy_layers)
    }

    /// Returns `true` when the presenter bridge is manually driven outside `El::retained_layer`.
    #[inline]
    pub(in crate::runtime::paint) fn has_manual_retained_layers(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(PresentBridge::is_manual_active)
    }

    /// Eligible retained layers already captured during the current `build()`.
    #[inline]
    pub(in crate::runtime::paint) fn eligible_retained_capture_count(&self) -> usize {
        self.present
            .as_deref()
            .map_or(0, PresentBridge::eligible_capture_count)
    }

    /// Returns `true` while `build()` is currently painting inside an active retained capture.
    #[inline]
    pub(in crate::runtime::paint) fn is_capturing_retained(&self) -> bool {
        self.present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .is_some_and(|c| c.children_active)
    }

    /// Returns `true` when a retained capture slot is open (including fixed-viewport roots before
    /// child capture activates).
    #[inline]
    pub(in crate::runtime::paint) fn has_open_retained_capture(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(|p| p.open_capture.is_some())
    }

    /// Expanded viewport cull rectangle in device pixels while capturing inside an active retained
    /// layer (falling back to `outer_clip_px` once off-screen overscan crosses the instance cap).
    #[inline]
    pub(in crate::runtime::paint) fn retained_capture_cull_px(&self) -> Option<[f32; 4]> {
        self.present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .filter(|c| c.children_active)
            .map(|c| {
                if c.budget_exceeded {
                    c.outer_clip_px
                } else {
                    c.cull_rect_px
                }
            })
    }

    /// Returns `true` when a retained capture drained instances inside an ancestor layer opened at
    /// `layer_start` during this frame's `build()`.
    #[inline]
    pub(in crate::runtime::paint) fn retained_drained_after(&self, layer_start: usize) -> bool {
        self.present
            .as_deref()
            .is_some_and(|p| p.drained_after(layer_start))
    }

    /// Bitmask of glyph atlas pages sampled by live retained layer `Arc<Vec<Instance>>` buffers.
    #[inline]
    pub(in crate::runtime::paint) fn pinned_retained_glyph_pages(&self) -> u32 {
        self.present
            .as_deref()
            .map_or(0, PresentBridge::pinned_glyph_pages)
    }
}

impl RuntimeCore {
    /// Presenter clock timestamp in seconds matching either the window's monotonic wall epoch or
    /// the deterministic headless virtual clock.
    #[inline]
    pub(crate) fn present_clock_s(&self) -> f64 {
        if self.wall_start.is_none() {
            return self.clock;
        }
        self.paint
            .present
            .as_deref()
            .map_or(self.clock, PresentBridge::wall_now_s)
    }

    /// Event timestamp in presenter seconds for pointer hit-testing against `PresentedFrame`.
    #[inline]
    pub(crate) fn present_event_time_s(&self) -> f64 {
        if self.wall_start.is_none() {
            return self.clock;
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return self.clock;
        };
        if let Some(at) = crate::input::time::current() {
            return bridge.secs_for_instant(at);
        }
        bridge.wall_now_s()
    }

    /// Lazily initializes `self.paint.present` on first opt-in retained layer or imperative call.
    pub(crate) fn ensure_present_bridge(&mut self, prefer_threaded: bool) -> &mut PresentBridge {
        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let virtual_clock = self.wall_start.is_none();
        let wall_start = self.wall_start;
        self.paint
            .present
            .get_or_insert_with(|| {
                let epoch = wall_start.unwrap_or_else(crate::time::now);
                Box::new(PresentBridge::new(
                    vp,
                    scale,
                    virtual_clock,
                    prefer_threaded,
                    epoch,
                ))
            })
            .as_mut()
    }

    /// Restores the non-retained base instance, mark, and overlay-hit streams before
    /// `PaintKeep::keep_swap()` runs.
    #[inline]
    pub(in crate::runtime::paint) fn begin_retained_paint(&mut self) {
        self.paint.keep.retained.clear_drawn_rects();
        self.record_retained_upload_prefix_baseline();
        self.sync_auto_pose_scrollport_for_paint();
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.begin_paint(&mut self.instances, &mut self.marks, &mut self.hit.overlay_hits);
        }
    }

    #[inline]
    pub(super) fn is_descendant_of(&self, mut idx: usize, ancestor: usize) -> bool {
        while let Some(p) = self.tree.nodes[idx].parent() {
            if p == ancestor {
                return true;
            }
            if p < ancestor {
                return false;
            }
            idx = p;
        }
        false
    }

    /// Opens capture for node `args.node_index` when it carries `El::retained_layer`.
    ///
    /// Sets `clip` and `pinh_clip` to `NO_CLIP` so outer viewport/ancestor clipping never pollutes
    /// inner node clips or drops scrolled-off rows / off-screen drawers at capture time.
    /// Ineligible subtrees still open in `early_fallback` mode so closing applies live translation,
    /// scroll offset, outer clip, and isolated opacity seamlessly.
    pub(in crate::runtime::paint) fn maybe_open_retained_layer(
        &mut self,
        mut args: RetainedOpenArgs,
        baked: Option<BakedRetainedFallback>,
        clip: &mut [f32; 4],
        pinh_clip: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        visible: &mut bool,
    ) {
        if self.paint.is_snapshot() {
            return;
        }
        let i = args.node_index;
        let Some(spec) = self.retained_layer_spec_for_node(i) else { return };
        if self.subtree_exiting(i) {
            return;
        }
        if self.paint.has_open_retained_capture() {
            let traits = spec
                .traits
                .union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
            if let Some(reason) = traits.first_unsupported() {
                let bridge = self.ensure_present_bridge(false);
                let duplicate_id = bridge.has_captured_id(spec.id);
                let pose = bridge.fallback_pose_for(&spec);
                bridge.frame_captures.push(CapturedLayer::Fallback {
                    id: spec.id,
                    traits,
                    reason,
                    pose,
                    duplicate_id,
                });
            }
            return;
        }

        let s = if args.scale.is_finite() && args.scale > 0.0 {
            args.scale
        } else {
            1.0
        };
        let root_node = self.tree.nodes[i].id;
        let base_bounds = PresentRect::from_edges(
            args.r_exact[0] / s,
            args.r_exact[1] / s,
            args.r_exact[2] / s,
            args.r_exact[3] / s,
        );
        let vp_px = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let mut outer_clip_px = [
            args.clip_px[0].max(vp_px[0]),
            args.clip_px[1].max(vp_px[1]),
            args.clip_px[2].min(vp_px[2]),
            args.clip_px[3].min(vp_px[3]),
        ];
        let base_clip = PresentRect::from_edges(
            outer_clip_px[0] / s,
            outer_clip_px[1] / s,
            outer_clip_px[2] / s,
            outer_clip_px[3] / s,
        );
        let spec = self.effective_retained_scroll_spec(i, root_node, base_bounds, spec);
        let baked_offset = self.preview_scroll_offset_for_open(i, root_node, s, &spec);
        let scroll_axes = self.tree.nodes[i]
            .scroll
            .map(|_| self.tree.nodes[i].scroll_axes);
        let virtual_window_y = self.virtual_capture_window_y(i);
        let (proven_interval, cull_rect_px, scroll_axes_mask) =
            Self::compute_bounded_capture_window(
                &spec,
                base_bounds,
                baked_offset,
                scroll_axes,
                virtual_window_y,
                s,
            );

        let identity_box_pose = spec.translation == rune_motion::Vec2::ZERO
            && spec.translation_spring.is_none()
            && (spec.opacity - 1.0).abs() <= 1e-4
            && spec.opacity_spring.is_none()
            && !spec.force_isolated
            && self.paint.present.as_deref().is_none_or(|b| {
                let fp = b.fallback_pose_for(&spec);
                fp.translation == rune_motion::Vec2::ZERO
                    && (fp.opacity - 1.0).abs() <= 1e-4
                    && !fp.force_isolated
            });
        let stationary_scrollport = !args.isolate
            && !self.tree.nodes[i].vis_flags.cache()
            && self.tree.nodes[i].scroll.is_some()
            && spec.scroll.is_some()
            && identity_box_pose;

        // Pre-trim ancestor rounded masks before `open_node_layers` runs: an inset rectangular
        // clip or stationary scrollport whose bounds clear every ancestor corner stays eligible
        // for `PoseOnly` instead of triggering `NonRectangularClip`.
        let mut eff_round = *rounded;
        if eff_round.is_some() {
            let mut eff_clip = args.clip_px;
            if stationary_scrollport {
                let r_hull = [
                    args.r_px[0].min(args.r_exact[0]),
                    args.r_px[1].min(args.r_exact[1]),
                    args.r_px[2].max(args.r_exact[2]),
                    args.r_px[3].max(args.r_exact[3]),
                ];
                eff_clip = intersect(eff_clip, r_hull);
            }
            trim_round_mask(&mut eff_clip, &mut eff_round, false);
        }
        args.has_rounded_clip = eff_round.is_some();

        let (subtree_traits, has_pose_blocking_descendants) = self.detect_subtree_traits(i, args);
        let mut detected = spec.traits.union(subtree_traits);
        let duplicate_id = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.has_captured_id(spec.id));
        if duplicate_id {
            detected = detected.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        let early_fallback = detected
            .first_unsupported()
            .or_else(|| baked.and_then(|b| b.reason_override));
        if self.try_passthrough_ineligible_scrollport_open(
            i, &spec, baked_offset, stationary_scrollport, has_pose_blocking_descendants,
            args.layer_depth, duplicate_id, detected, early_fallback, baked.is_some(),
        ) {
            return;
        }
        // Keep a stationary scroll viewport's own background, border, shadows, and root wheel/hit
        // targets in the fixed non-posed prefix so scrolling content never slides the viewport box.
        let fixed_viewport_box = early_fallback.is_none() && stationary_scrollport;

        if !fixed_viewport_box {
            if let Some(baked) = baked {
                if spec.scroll.is_some() {
                    let snap_edge = |v: f32| if baked.gliding { v } else { v.round() };
                    outer_clip_px = [
                        outer_clip_px[0].max(snap_edge(args.r_exact[0])),
                        outer_clip_px[1].max(snap_edge(args.r_exact[1])),
                        outer_clip_px[2].min(snap_edge(args.r_exact[2])),
                        outer_clip_px[3].min(snap_edge(args.r_exact[3])),
                    ];
                }
                *clip = outer_clip_px;
            } else {
                *clip = NO_CLIP;
                *pinh_clip = NO_CLIP;
                if early_fallback.is_none() {
                    *rounded = None;
                }
                if !*visible
                    && args.r_exact[2] >= cull_rect_px[0]
                    && args.r_exact[0] <= cull_rect_px[2]
                    && args.r_exact[3] >= cull_rect_px[1]
                    && args.r_exact[1] <= cull_rect_px[3]
                {
                    *visible = true;
                    self.paint.seen.set(i, true);
                }
            }
            if early_fallback.is_none() {
                self.paint.keep.retained.begin_open_capture();
            }
            self.paint.keep.cycles.begin_retained_capture();
        }

        let inst_start = self.instances.len();
        let surface_start = self.surfaces.len();
        let hit_start = self.hit.hits.len();
        let wheel_start = self.hit.wheel_hits.len();
        let help_start = self.hit.help_hits.len();
        let drop_start = self.hit.drop_hits.len();
        let overlay_start = self.hit.overlay_hits.len();
        let shader_start = self.paint.element_shaders.len();
        let mask_start = self.paint.layer_masks.len();
        let material_start = self.paint.materials.len();

        self.paint.fast.retained_unshiftable_shape = false;
        self.paint.fast.retained_unquantized_tri = false;
        self.paint.fast.retained_parent_rigid = args.parent_rigid;
        self.paint.fast.retained_outer_fade = args.fade;
        self.paint.fast.retained_outer_fade_origin = args.fade_origin;
        let prefer_threaded = early_fallback.is_none() && spec.prefer_threaded;
        let bridge = self.ensure_present_bridge(prefer_threaded);
        bridge.open_fallback_baked = baked.map(|b| (i, b.gliding, b.scroll_delta, b.moving));
        bridge.open_capture = Some(OpenRetainedCapture {
            node_index: i,
            root_node,
            spec,
            layer_depth: args.layer_depth,
            inst_start,
            surface_start,
            hit_start,
            wheel_start,
            help_start,
            drop_start,
            overlay_start,
            shader_start,
            mask_start,
            material_start,
            base_bounds,
            base_clip,
            outer_clip_px,
            cull_rect_px,
            dpi_scale: s,
            baked_scroll_offset: baked_offset,
            proven_interval,
            scroll_axes_mask,
            culled_any: false,
            fixed_viewport_box,
            children_active: !fixed_viewport_box,
            cycles_active: !fixed_viewport_box,
            budget_exceeded: false,
            early_traits: detected,
            has_pose_blocking_descendants,
            early_fallback,
            duplicate_id,
        });
    }

    /// Closes an enclosing ancestor `Kind::Layer` without folding when a retained child drained
    /// inside it; returns `true` if handled (leaving `folded = false`).
    #[inline]
    pub(in crate::runtime::paint) fn close_retained_ancestor_layer(
        &mut self,
        start: usize,
    ) -> bool {
        if !self.paint.retained_drained_after(start) {
            return false;
        }
        self.instances.push(crate::render::Instance::end_layer());
        if let Some(&mark) = self.marks.get(start) {
            self.marks.push(mark);
        }
        true
    }

    /// Returns `true` when the currently open retained capture is rooted at `node_index`.
    #[inline]
    pub(in crate::runtime::paint) fn retained_capture_is_node(&self, node_index: usize) -> bool {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .is_some_and(|c| c.node_index == node_index)
    }

    /// Returns `true` when closing layers to `to_parent` exits the currently open retained capture.
    #[inline]
    pub(in crate::runtime::paint) fn retained_capture_exits(
        &self,
        to_parent: Option<Option<usize>>,
    ) -> bool {
        let Some(cap) = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
        else {
            return false;
        };
        let Some(mut parent) = to_parent else {
            return true;
        };
        while let Some(p) = parent {
            if p == cap.node_index {
                return false;
            }
            parent = self.tree.nodes[p].parent();
        }
        true
    }

    /// Layer stack depth recorded when the currently open retained capture began.
    #[inline]
    pub(in crate::runtime::paint) fn retained_capture_layer_depth(&self) -> usize {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .map_or(0, |c| c.layer_depth)
    }

    /// Finalizes the open retained capture right after its own inner `Kind::Layer` scopes closed
    /// and right before any enclosing ancestor `Kind::Layer` closes.
    pub(in crate::runtime::paint) fn close_open_retained_capture(&mut self) {
        let Some(cap) = self.paint.present.as_deref_mut().and_then(|p| p.open_capture.take()) else {
            return;
        };
        self.close_retained_capture_slide(&cap);
        let mut traits = cap.early_traits;
        if let Some(reason) = cap.early_fallback {
            if cap.cycles_active {
                self.paint.keep.cycles.end_retained_capture(false);
            }
            self.invalidate_retained_keep_capture(&cap);
            self.apply_retained_fallback(cap, traits, reason);
            return;
        }
        let inst_start = cap.inst_start.min(self.instances.len());
        let slice = &self.instances[inst_start..];
        if self.surfaces.len() > cap.surface_start {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
        }
        if self.paint.materials.len() > cap.material_start {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
        }
        if self.hit.drop_hits.len() > cap.drop_start {
            // Preserve exact native drop-target hit sequence ordering across portals/popovers.
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        if self.paint.element_shaders.len() > cap.shader_start
            || self.paint.layer_masks.len() > cap.mask_start
            || self.paint.layer_drop_shadows.iter().any(|d| d.layer_instance as usize >= inst_start)
            || self.paint.layer_motion_blurs.iter().any(|d| d.layer_instance as usize >= inst_start)
            || self.paint.layer_scroll_fade_blurs.iter().any(|d| d.layer_instance as usize >= inst_start)
        {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
        }
        for inst in slice {
            match inst.kind() {
                Some(Kind::BackdropBlur) => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                Some(Kind::Effect) => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
                }
                Some(Kind::Layer) if inst.is_affine_layer() || inst.border[1] != 0.0 => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
                }
                Some(Kind::Layer) if inst.params[2] > 0.0 => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                _ => {}
            }
            // Outer inherited fades/rounded clips and root scroll fades are rejected up front in
            // `detect_subtree_traits`; once `cap.children_active` reset outer `clip` to `NO_CLIP`,
            // any `inst.fade != [0; 4]` in `slice` is strictly content-local and translates with
            // `projection.xy`.
            if !cap.children_active
                && !matches!(inst.kind(), Some(Kind::LayerEnd))
                && inst.fade != [0; 4]
            {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
        }
        if let Some(reason) = traits.first_unsupported() {
            if cap.fixed_viewport_box && self.retained_presenter_scroll_idle(&cap.spec) {
                self.close_passthrough_ineligible_scrollport(cap, traits, reason, true);
                return;
            }
            if cap.cycles_active {
                self.paint.keep.cycles.end_retained_capture(false);
            }
            self.invalidate_retained_keep_capture(&cap);
            self.apply_retained_fallback(cap, traits, reason);
            return;
        }

        // Outer ancestor clip entered as NO_CLIP, so every closed clip edge here is a real inner
        // rectangular clip authored inside the subtree — keep all inner clips intact!
        let base_scroll_offset = self.baked_scroll_offset_for_capture(cap.root_node, &cap.spec);
        let mut painted_coverage =
            self.compute_painted_coverage(&cap, base_scroll_offset, &self.instances[inst_start..]);
        let virtual_window =
            self.build_virtual_window_certificate(&cap, base_scroll_offset, &mut painted_coverage);
        if self.should_passthrough_ineligible_scrollport_close(&cap, &painted_coverage) {
            let memoize = painted_coverage.has_inner_layers_or_effects
                || painted_coverage.enclosing_layer_depth > 0
                || painted_coverage.clip_provenance
                    != crate::present::ClipProvenance::ProvenFixedRect;
            self.close_passthrough_ineligible_scrollport(
                cap,
                LayerTraits::SUPPORTED_2D,
                crate::present::FallbackReason::StickyOverlap,
                memoize,
            );
            return;
        }
        if cap.cycles_active {
            self.paint.keep.cycles.end_retained_capture(true);
        }
        let content_hash = hash_retained_content(
            cap.dpi_scale,
            cap.base_bounds,
            cap.base_clip,
            base_scroll_offset,
            &self.instances[inst_start..],
        );
        let pages_mask = glyph_pages_mask(&self.instances[inst_start..]);

        let to_local_rect = |rect: [f32; 4]| {
            PresentRect::from_edges(
                rect[0] - cap.base_bounds.x + base_scroll_offset.x,
                rect[1] - cap.base_bounds.y + base_scroll_offset.y,
                rect[2] - cap.base_bounds.x + base_scroll_offset.x,
                rect[3] - cap.base_bounds.y + base_scroll_offset.y,
            )
        };
        let hit_start = cap.hit_start.min(self.hit.hits.len());
        let wheel_start = cap.wheel_start.min(self.hit.wheel_hits.len());
        let help_start = cap.help_start.min(self.hit.help_hits.len());
        let overlay_start = cap.overlay_start.min(self.hit.overlay_hits.len());
        let content_idx = self.paint.eligible_retained_capture_count();
        let (key, instances, marks) = {
            let Some(bridge) = self.paint.present.as_deref_mut() else {
                return;
            };
            let inst_len = self.instances.len() - inst_start;
            let marks_slice = (self.track_marks && self.marks.len() >= inst_start)
                .then(|| &self.marks[inst_start..]);
            let reused = bridge
                .prev_content(cap.spec.id)
                .filter(|prev| {
                    prev.content_hash == content_hash
                        && instances_bytes_eq(&prev.instances, &self.instances[inst_start..])
                        && prev.marks.as_deref().map(Vec::as_slice) == marks_slice
                })
                .map(|prev| (prev.key, Arc::clone(&prev.instances), prev.marks.clone()));
            if let Some(hit) = reused {
                self.instances.truncate(inst_start);
                if self.track_marks && self.marks.len() > inst_start {
                    self.marks.truncate(inst_start);
                }
                hit
            } else {
                let key = bridge.alloc_content_key();
                let mut inst_arc = bridge.take_pooled_instance_arc(inst_len);
                Arc::make_mut(&mut inst_arc).extend(self.instances.drain(inst_start..));
                let marks = if self.track_marks && self.marks.len() >= inst_start {
                    let mark_len = self.marks.len() - inst_start;
                    let mut mark_arc = bridge.take_pooled_mark_arc(mark_len);
                    Arc::make_mut(&mut mark_arc).extend(self.marks.drain(inst_start..));
                    Some(mark_arc)
                } else {
                    None
                };
                (key, inst_arc, marks)
            }
        };
        self.paint.truncate_selection_rects(inst_start);
        self.record_and_rebase_retained_keep(
            &cap,
            content_idx,
            key,
            [
                inst_start,
                hit_start,
                wheel_start,
                help_start,
                overlay_start,
            ],
        );
        self.capture_retained_drawn_rects(&cap, base_scroll_offset);

        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
        let mut targets = bridge.take_pooled_targets(self.hit.hits.len() - hit_start);
        for (node_id, rect) in self.hit.hits.drain(hit_start..) {
            let target = TargetId(node_id.0);
            let generation = bridge.target_generation_for(target);
            targets.push(RetainedTargetBinding {
                target,
                generation,
                node_id,
                local_rect: to_local_rect(rect),
            });
        }
        let mut wheel_targets =
            bridge.take_pooled_wheel_targets(self.hit.wheel_hits.len() - wheel_start);
        wheel_targets.extend(
            self.hit
                .wheel_hits
                .drain(wheel_start..)
                .map(|(id, r)| (id, to_local_rect(r))),
        );
        let mut help_targets =
            bridge.take_pooled_help_targets(self.hit.help_hits.len() - help_start);
        help_targets.extend(
            self.hit
                .help_hits
                .drain(help_start..)
                .map(|(id, r, seq, link)| {
                    (id, to_local_rect(r), seq.saturating_sub(hit_start), link)
                }),
        );
        let mut overlay_local_rects =
            bridge.take_pooled_overlay_local_rects(self.hit.overlay_hits.len() - overlay_start);
        overlay_local_rects.extend(
            self.hit
                .overlay_hits
                .drain(overlay_start..)
                .map(to_local_rect),
        );
        let overlay_occluders = bridge.take_pooled_overlay_occluders();
        self.hit.invalidate_grids();

        if !instances.is_empty() {
            bridge.drained_z_slots.push(inst_start);
        }
        let layer_id = cap.spec.id;
        bridge.frame_captures.push(CapturedLayer::Eligible {
            spec: Box::new(cap.spec),
            content: Box::new(RetainedLayerContent {
                key,
                layer_id,
                root_node: cap.root_node,
                base_bounds: cap.base_bounds,
                base_clip: cap.base_clip,
                base_scroll_offset,
                dpi_scale: cap.dpi_scale,
                instances,
                marks,
                z_slot: inst_start,
                surface_slot: cap.surface_start,
                hit_slot: cap.hit_start,
                wheel_slot: cap.wheel_start,
                help_slot: cap.help_start,
                drop_slot: cap.drop_start,
                overlay_slot: self.hit.overlay_hits.len(),
                overlay_occluders,
                occluders_overflowed: false,
                targets,
                wheel_targets,
                help_targets,
                overlay_local_rects,
                glyph_pages_mask: pages_mask,
                painted_coverage,
                virtual_window,
                scroll_chrome: None,
                content_hash,
            }),
        });
    }
}
