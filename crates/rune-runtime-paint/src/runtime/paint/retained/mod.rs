//! Paint-time capture, automatic Phase 1 eligibility detection, off-screen/scrolled-off culling
//! expansion, and zero-rebuild presenter re-composition for [`crate::El::retained_layer`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::sync::Arc;

use rune_paint::{Kind, NO_CLIP};

use super::content::clip::trim_round_mask;
use crate::present::{
    CapturedLayer, LayerTraits, OpenRetainedCapture, PresentBridge, PresentRect,
    RetainedLayerContent, RetainedTargetBinding, TargetId, instances_bytes_eq,
};
use crate::runtime::RuntimeCore;
use crate::runtime::rect::intersect;

#[doc(hidden)] pub mod chrome;
#[doc(hidden)] pub mod coverage;
#[doc(hidden)] pub mod drawn_rects;
#[doc(hidden)] pub mod fallback;
#[doc(hidden)] pub mod keep;
#[doc(hidden)] pub mod latch;
#[doc(hidden)] pub mod passthrough;
#[doc(hidden)] pub mod pose;
#[doc(hidden)] pub mod scroll_fade;
#[doc(hidden)] pub mod stationary;
#[doc(hidden)] pub mod touch_pose;
#[doc(hidden)] pub mod virtual_window;
#[doc(hidden)] pub mod wheel_pose;

#[doc(hidden)] pub use fallback::BakedRetainedFallback;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use fallback::repack_fade_for_clip;

/// Converts viewport-space hit edges `[left, top, right, bottom]` into retained-layer
/// content-local points, accumulating in `f64` and quantizing onto the `1/64 pt` grid so `f32`
/// cancellation across fractional-DPI scroll offsets does not churn
/// `CommittedLayerMeta::hit_regions`. Positive spans narrower than `1/64 pt` (or collapsed by
/// quantization) keep unquantized `f32` edges so tiny hit rects are neither dropped nor inflated.
#[inline]
#[doc(hidden)]
pub fn retained_local_rect(
    rect: [f32; 4],
    base_bounds: PresentRect,
    base_scroll_offset: rune_motion::Vec2,
) -> PresentRect {
    let axis = |lo: f32, hi: f32, base: f32, offset: f32| {
        let base = f64::from(base);
        let offset = f64::from(offset);
        let raw0 = (f64::from(lo) - base) + offset;
        let raw1 = (f64::from(hi) - base) + offset;
        let q0 = crate::runtime::paint::inh::quantize_px_f64(raw0);
        let q1 = crate::runtime::paint::inh::quantize_px_f64(raw1);
        if hi > lo
            && lo.is_finite()
            && hi.is_finite()
            && raw0.is_finite()
            && raw1.is_finite()
            && (q1 <= q0 || raw1 - raw0 < 1.0 / 64.0)
        {
            let f0 = raw0 as f32 + 0.0;
            let raw1_f32 = raw1 as f32 + 0.0;
            let f1 = if raw1_f32 > f0 || !f0.is_finite() || f0 == f32::MAX {
                raw1_f32
            } else {
                f0.next_up()
            };
            (f0, f1)
        } else {
            (q0, q1)
        }
    };
    let (l, r) = axis(rect[0], rect[2], base_bounds.x, base_scroll_offset.x);
    let (t, b) = axis(rect[1], rect[3], base_bounds.y, base_scroll_offset.y);
    PresentRect::from_edges(l, t, r, b)
}

/// Returns the vertical offset evaluated against `stick_bottom`'s `AT_BOTTOM` cutoff, or `None`
/// when an active `WheelEase` aims at the end (`ends_at_end()`) or carries a non-finite target.
///
/// Only `ScrollMode::Wheel` evaluates `WheelEase::target()` so a first upward notch leaving
/// `stick_bottom` is checked against its aim before `st.offset` crosses `st.max - AT_BOTTOM`.
/// `Rest`, `Pinned`, `Momentum`, and `Glide` continue to evaluate raw `st.offset`.
#[inline]
#[doc(hidden)]
pub fn stick_bottom_eval_y(st: &crate::runtime::ScrollState) -> Option<f64> {
    match st.mode.wheel() {
        Some(c) if c.ends_at_end() || !c.target().is_finite() => None,
        Some(c) => Some(c.target()),
        None => Some(st.offset),
    }
}

/// Returns `true` when a `stick_bottom` scrollport must stay off `PoseOnly` (pinned, active
/// slack, non-finite `offset`/`max`, end-aimed or non-finite active `WheelEase`, or an evaluated
/// offset not strictly above `st.max - AT_BOTTOM`).
#[inline]
#[doc(hidden)]
pub fn stick_bottom_blocks_pose(st: &crate::runtime::ScrollState) -> bool {
    stick_bottom_blocks_pose_at(st, None)
}

/// Like [`stick_bottom_blocks_pose`], substituting an explicit candidate `target_y` (such as a
/// pre-arm `aim_y`) while still failing closed on pinned, slack, non-finite state, or an
/// end-aimed / non-finite active `WheelEase`.
#[inline]
#[doc(hidden)]
pub fn stick_bottom_blocks_pose_at(
    st: &crate::runtime::ScrollState,
    target_y: Option<f64>,
) -> bool {
    if st.pinned()
        || st.slack.height() != 0.0
        || st.slack.moving()
        || !st.offset.is_finite()
        || !st.max.is_finite()
    {
        return true;
    }
    let Some(wheel_or_offset) = stick_bottom_eval_y(st) else {
        return true;
    };
    let eval_y = target_y.unwrap_or(wheel_or_offset);
    !(eval_y.is_finite() && eval_y < st.max - crate::runtime::scroll::bottom::AT_BOTTOM)
}

/// Arguments passed from `RuntimeCore::build` when evaluating a node carrying `El::retained_layer`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct RetainedOpenArgs {
    #[doc(hidden)] pub node_index: usize,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub r_px: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub clip_px: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub parent_rigid: [f32; 2],
    #[doc(hidden)] pub has_rounded_clip: bool,
    #[doc(hidden)] pub is_turned: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub blur: f32,
    #[doc(hidden)] pub lifted: bool,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub layer_depth: usize,
}

impl PaintRetainedCoreExt for RuntimeCore {
    /// Lazily initializes `self.paint.present` on imperative presenter calls
    /// (`Runtime::present_send_property`, `Runtime::present_apply_patch`), latching
    /// `RETAINED_LAYER` so consumer paths in `rune` and `rune-render` stay active.
    fn ensure_present_bridge(&mut self, prefer_threaded: bool) -> &mut PresentBridge {
        if PresentBridge::ENABLED {
            rune_core::render_used::mark_retained_layer();
        }
        self.ensure_present_bridge_inner(prefer_threaded)
    }

    /// Non-latching counterpart called only from `retained` paths already gated by
    /// `rune_core::render_used::retained_layer_used()`.
    fn ensure_present_bridge_inner(
        &mut self,
        prefer_threaded: bool,
    ) -> &mut PresentBridge {
        debug_assert!(
            !PresentBridge::ENABLED || rune_core::render_used::retained_layer_used(),
            "ensure_present_bridge_inner called without mark_retained_layer()"
        );
        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let virtual_clock = self.wall_start.is_none();
        let wall_start = self.wall_start;
        self.paint
            .present
            .get_or_insert_with(|| {
                let epoch = wall_start.unwrap_or_else(crate::time::now);
                Box::new(PresentBridge::new_latched(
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
    #[cold]
    #[inline(never)]
    fn begin_retained_paint_impl(&mut self) {
        if !PresentBridge::ENABLED {
            return;
        }
        self.clear_lazy_chrome_arm_slot();
        self.paint.keep.or_insert().retained.clear_drawn_rects();
        self.record_retained_upload_prefix_baseline();
        self.sync_auto_pose_scrollport_for_paint();
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.begin_paint(&mut self.instances, &mut self.marks, &mut self.hit.overlay_hits);
        }
    }

    #[inline]
    fn is_descendant_of(&self, mut idx: usize, ancestor: usize) -> bool {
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
    #[cold]
    #[inline(never)]
    fn maybe_open_retained_layer_impl(
        &mut self,
        mut args: RetainedOpenArgs,
        baked: Option<BakedRetainedFallback>,
        clip: &mut [f32; 4],
        pinh_clip: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        visible: &mut bool,
    ) {
        if !PresentBridge::ENABLED || self.paint.is_snapshot() {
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
                let bridge = self.ensure_present_bridge_inner(false);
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

        let duplicate_id = self.paint.present.as_deref().is_some_and(|b| b.has_captured_id(spec.id));
        let (close_memo, evicted_close_memo) = if passthrough::has_close_ineligible_memo(self, spec.id) {
            let memo = self.close_ineligible_memo(spec.id, baked_offset, i);
            (memo, memo.is_none() && !passthrough::has_close_ineligible_memo(self, spec.id))
        } else {
            (None, false)
        };
        if let Some((traits, reason)) = close_memo
            && stationary_scrollport && baked.is_none() && !duplicate_id
        {
            let flags = fallback::traits::ensure_close_ineligible_memo_flags(self, spec.id, i);
            if fallback::traits::can_skip_traits_for_close_memo(self, root_node, &spec, args, flags) {
                self.ensure_present_bridge_inner(false).frame_captures.push(CapturedLayer::Fallback {
                    id: spec.id, traits, reason, pose: passthrough::IDENTITY_FALLBACK_POSE, duplicate_id: false,
                });
                return;
            }
        }

        let (subtree_traits, has_pose_blocking_descendants) = self.detect_subtree_traits(i, args);
        let mut detected = spec.traits.union(subtree_traits);
        if duplicate_id {
            detected = detected.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        let early_fallback = detected
            .first_unsupported()
            .or_else(|| baked.and_then(|b| b.reason_override));
        if self.try_passthrough_ineligible_scrollport_open(
            i, &spec, stationary_scrollport, has_pose_blocking_descendants, args.layer_depth,
            duplicate_id, detected, early_fallback, baked.is_some(), close_memo, evicted_close_memo,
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
                self.paint.keep.or_insert().retained.begin_open_capture();
            }
            self.paint.keep.or_insert().cycles.begin_retained_capture();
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

        let fast = self.paint.fast.or_insert();
        fast.retained_unshiftable_shape = false;
        fast.retained_unquantized_tri = false;
        fast.retained_parent_rigid = args.parent_rigid;
        fast.retained_outer_fade = args.fade;
        fast.retained_outer_fade_origin = args.fade_origin;
        let prefer_threaded = early_fallback.is_none() && spec.prefer_threaded;
        let bridge = self.ensure_present_bridge_inner(prefer_threaded);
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
            stationary: crate::present::StationaryCapture::default(),
            scroll_fade: None,
        });
    }

    /// Finalizes the open retained capture right after its own inner `Kind::Layer` scopes closed
    /// and right before any enclosing ancestor `Kind::Layer` closes.
    #[cold]
    #[inline(never)]
    fn close_open_retained_capture_impl(&mut self) {
        if !PresentBridge::ENABLED {
            return;
        }
        let Some(mut cap) = self.paint.present.as_deref_mut().and_then(|p| p.open_capture.take()) else {
            return;
        };
        self.close_retained_capture_slide(&cap);
        let mut traits = cap.early_traits;
        if let Some(reason) = cap.early_fallback {
            if cap.cycles_active {
                self.paint.keep.or_insert().cycles.end_retained_capture(false);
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
        if cap.scroll_fade.is_none()
            && !cap.fixed_viewport_box
            && self
                .tree
                .nodes
                .get(cap.node_index)
                .is_some_and(scroll_fade::is_certifiable_root_scroll_fade)
        {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
        }
        if let Some(reason) = traits.first_unsupported() {
            if cap.scroll_fade.is_some() {
                let memoize = cap.fixed_viewport_box;
                self.abort_scroll_fade_capture_and_retry(cap, traits, reason, memoize, true);
                return;
            }
            if cap.fixed_viewport_box && self.retained_presenter_scroll_idle(&cap.spec) {
                self.close_passthrough_ineligible_scrollport(cap, traits, reason, true);
                return;
            }
            if cap.cycles_active {
                self.paint.keep.or_insert().cycles.end_retained_capture(false);
            }
            self.invalidate_retained_keep_capture(&cap);
            self.apply_retained_fallback(cap, traits, reason);
            return;
        }

        let (stationary_spans, stationary_span_count, stationary_targets) =
            self.finalize_retained_stationary_spans(&mut cap, inst_start);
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
            if cap.scroll_fade.is_some() {
                self.abort_scroll_fade_capture_and_retry(
                    cap,
                    LayerTraits::SUPPORTED_2D,
                    crate::present::FallbackReason::StickyOverlap,
                    memoize,
                    true,
                );
                return;
            }
            self.close_passthrough_ineligible_scrollport(
                cap,
                LayerTraits::SUPPORTED_2D,
                crate::present::FallbackReason::StickyOverlap,
                memoize,
            );
            return;
        }
        let scroll_fade = match cap.scroll_fade {
            Some(sf_cap) => match self.certify_retained_scroll_fade(
                &cap,
                sf_cap,
                inst_start,
                &mut painted_coverage,
            ) {
                Ok(spec) => spec,
                Err((reason, memoize)) => {
                    let fail_traits = if reason == crate::present::FallbackReason::NonRectangularClip
                    {
                        LayerTraits::SUPPORTED_2D.with_non_rectangular_clip()
                    } else {
                        LayerTraits::SUPPORTED_2D
                    };
                    self.abort_scroll_fade_capture_and_retry(cap, fail_traits, reason, memoize, false);
                    return;
                }
            },
            None => None,
        };
        if cap.cycles_active {
            self.paint.keep.or_insert().cycles.end_retained_capture(true);
        }
        let active_stationary = &stationary_spans[..stationary_span_count as usize];
        let (content_hash, pages_mask) = rune_present::content::hash_and_scan_retained_content(
            cap.dpi_scale,
            cap.base_bounds,
            cap.base_clip,
            base_scroll_offset,
            &self.instances[inst_start..],
            active_stationary,
            scroll_fade.as_ref(),
        );

        let to_local_rect =
            |rect: [f32; 4]| retained_local_rect(rect, cap.base_bounds, base_scroll_offset);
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
                        && prev.stationary_span_count == stationary_span_count
                        && prev.stationary_spans() == active_stationary
                        && crate::present::RetainedScrollFadeSpec::opt_bit_eq(
                            prev.scroll_fade.as_ref(),
                            scroll_fade.as_ref(),
                        )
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
        let to_stationary_rect =
            |rect: [f32; 4]| retained_local_rect(rect, cap.base_bounds, rune_motion::Vec2::ZERO);
        let mut has_stationary_targets = false;
        let mut targets = bridge.take_pooled_targets(self.hit.hits.len() - hit_start);
        for (rel_idx, (node_id, rect)) in self.hit.hits.drain(hit_start..).enumerate() {
            let target = TargetId(node_id.0);
            let generation = bridge.target_generation_for(target);
            let stationary = cap.stationary.contains_hit(rel_idx as u32);
            has_stationary_targets |= stationary;
            let local_rect = if stationary { to_stationary_rect(rect) } else { to_local_rect(rect) };
            targets.push(RetainedTargetBinding { target, generation, node_id, local_rect, stationary });
        }
        let mut wheel_targets =
            bridge.take_pooled_wheel_targets(self.hit.wheel_hits.len() - wheel_start);
        wheel_targets.extend(self.hit.wheel_hits.drain(wheel_start..).enumerate().map(|(i, (id, r))| {
            (id, if cap.stationary.contains_wheel(i as u32) { to_stationary_rect(r) } else { to_local_rect(r) })
        }));
        let mut help_targets =
            bridge.take_pooled_help_targets(self.hit.help_hits.len() - help_start);
        help_targets.extend(self.hit.help_hits.drain(help_start..).enumerate().map(|(i, (id, r, seq, link))| {
            let lr = if cap.stationary.contains_help(i as u32) { to_stationary_rect(r) } else { to_local_rect(r) };
            (id, lr, seq.saturating_sub(hit_start), link)
        }));
        let mut overlay_local_rects =
            bridge.take_pooled_overlay_local_rects(self.hit.overlay_hits.len() - overlay_start);
        overlay_local_rects.extend(self.hit.overlay_hits.drain(overlay_start..).enumerate().map(|(i, r)| {
            if cap.stationary.contains_overlay(i as u32) { to_stationary_rect(r) } else { to_local_rect(r) }
        }));
        let overlay_occluders = bridge.take_pooled_overlay_occluders();
        self.hit.invalidate_grids();

        if !instances.is_empty() {
            bridge.drained_z_slots.push(inst_start);
        }
        let arm_lazy_chrome = cap.fixed_viewport_box && cap.spec.scroll.is_some();
        let cap_node_index = cap.node_index;
        let layer_id = cap.spec.id;
        bridge.frame_captures.push(CapturedLayer::Eligible {
            spec: cap.spec,
            content: RetainedLayerContent {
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
                scroll_fade,
                stationary_span_count,
                stationary_spans,
                stationary_targets,
                has_stationary_targets,
                content_hash,
            },
        });
        if arm_lazy_chrome {
            self.arm_lazy_chrome_thumb_slot(cap_node_index);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedCoreExt {
    fn ensure_present_bridge(&mut self, prefer_threaded: bool) -> &mut PresentBridge;
    fn ensure_present_bridge_inner(&mut self, prefer_threaded: bool) -> &mut PresentBridge;
    fn begin_retained_paint_impl(&mut self);
    fn is_descendant_of(&self, idx: usize, ancestor: usize) -> bool;
    fn maybe_open_retained_layer_impl(&mut self, args: RetainedOpenArgs, baked: Option<BakedRetainedFallback>, clip: &mut [f32; 4], pinh_clip: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, visible: &mut bool);
    fn close_open_retained_capture_impl(&mut self);
}
