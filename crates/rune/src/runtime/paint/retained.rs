//! Paint-time capture, automatic Phase 1 eligibility detection, higher-z `overlay_occluders`
//! collection, and zero-rebuild presenter re-composition for [`crate::El::retained_layer`].

use std::sync::Arc;

use rune_motion::Vec2;
use rune_paint::Kind;

use super::state::PaintState;
use crate::present::{
    CapturedLayer, LayerTraits, MAX_OVERLAY_OCCLUDERS, OpenRetainedCapture, PresentBridge,
    PresentRect, RetainedLayerContent, RetainedTargetBinding, TargetId, glyph_pages_mask,
    hash_retained_content, instances_bytes_eq, normalize_outer_clip,
};
use crate::runtime::RuntimeCore;

/// Arguments passed from `RuntimeCore::build` when evaluating a node carrying `El::retained_layer`.
#[derive(Clone, Copy)]
pub(in crate::runtime::paint) struct RetainedOpenArgs {
    pub(in crate::runtime::paint) node_index: usize,
    pub(in crate::runtime::paint) scale: f32,
    pub(in crate::runtime::paint) r_exact: [f32; 4],
    pub(in crate::runtime::paint) clip_px: [f32; 4],
    pub(in crate::runtime::paint) fade: [f32; 4],
    pub(in crate::runtime::paint) has_rounded_clip: bool,
    pub(in crate::runtime::paint) is_turned: bool,
    pub(in crate::runtime::paint) in_cache: bool,
    pub(in crate::runtime::paint) blur: f32,
    pub(in crate::runtime::paint) lifted: bool,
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

    /// Returns `true` while `build()` is currently painting inside an open retained capture.
    #[inline]
    pub(in crate::runtime::paint) fn is_capturing_retained(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(|p| p.open_capture.is_some())
    }

    /// Returns `true` when a retained capture drained instances inside an ancestor layer opened at
    /// `layer_start` during this frame's `build()`.
    #[inline]
    pub(in crate::runtime::paint) fn retained_drained_after(&self, layer_start: usize) -> bool {
        self.present
            .as_deref()
            .is_some_and(|p| p.drained_after(layer_start))
    }

    /// Bitmask of glyph atlas pages sampled by live retained layer `Arc<[Instance]>` slices.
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
        if self.paint.present.is_none() {
            let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
            let virtual_clock = self.wall_start.is_none();
            let epoch = self.wall_start.unwrap_or_else(crate::time::now);
            self.paint.present = Some(Box::new(PresentBridge::new(
                vp,
                self.env.scale,
                virtual_clock,
                prefer_threaded,
                epoch,
            )));
        }
        self.paint.present.as_deref_mut().unwrap()
    }

    /// Restores the non-retained base instance stream before `PaintKeep::keep_swap()` runs.
    #[inline]
    pub(in crate::runtime::paint) fn begin_retained_paint(&mut self) {
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.begin_paint(&mut self.instances, &mut self.marks);
        }
    }

    /// Scans the subtree rooted at `root_idx` for static/runtime Phase 1 exclusion traits before
    /// draining instances, so ineligible subtrees stay on the standard paint path cleanly.
    fn detect_subtree_traits(&self, root_idx: usize, args: RetainedOpenArgs) -> LayerTraits {
        let mut traits = LayerTraits::SUPPORTED_2D;
        if args.blur > 0.0 {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
        }
        if args.has_rounded_clip || args.fade != [0.0; 4] {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
        }
        if args.is_turned {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
        }
        if args.in_cache || args.lifted {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        let app_ime = self.edit.app_ime_composing();
        let n_nodes = self.tree.nodes.len();
        for j in root_idx..n_nodes {
            if j > root_idx && !self.is_descendant_of(j, root_idx) {
                break;
            }
            let node = &self.tree.nodes[j];
            if node.vis.surface.is_some() {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
            }
            if node.vis.slant != 0.0 {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
            }
            if node.vis.clip_radius.is_some() {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
            if j > root_idx && node.vis_flags.raise() {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
            }
            if node.ime_cursor() && app_ime {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_composing_ime());
            }
            if let Some(vc) = node.vis.cold.get() {
                if vc.backdrop_blur > 0.0 {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                if vc.affine.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
                }
                if vc.mask.is_some() || vc.shader.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
                }
            }
            if let Some(c) = node.cold.get() {
                if c.native_view.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
                }
                if c.material.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                if c.sticky.is_some()
                    || (j > root_idx && (c.above.is_some() || c.retained_layer.is_some()))
                    || node.is_portal_surface()
                {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
                }
                if c.input
                    .as_deref()
                    .is_some_and(|inp| inp.edit.preedit().is_some())
                {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_composing_ime());
                }
            }
        }
        traits
    }

    #[inline]
    fn is_descendant_of(&self, mut idx: usize, ancestor: usize) -> bool {
        while let Some(p) = self.tree.nodes[idx].parent {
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

    /// Opens capture for node `args.node_index` if it carries `El::retained_layer` and is eligible.
    pub(in crate::runtime::paint) fn maybe_open_retained_layer(&mut self, args: RetainedOpenArgs) {
        if self.paint.is_snapshot() {
            return;
        }
        let i = args.node_index;
        let Some(spec) = self.tree.nodes[i]
            .cold
            .get()
            .and_then(|c| c.retained_layer.as_deref())
            .cloned()
        else {
            return;
        };
        if self.subtree_exiting(i) {
            return;
        }
        // Nested retained layers inside an already-open retained capture fall back cleanly.
        if self.paint.is_capturing_retained() {
            let bridge = self.ensure_present_bridge(false);
            let traits = spec
                .traits
                .union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
            if let Some(reason) = traits.first_unsupported() {
                bridge.frame_captures.push(CapturedLayer::Fallback {
                    id: spec.id,
                    traits,
                    reason,
                });
            }
            return;
        }
        let detected = spec.traits.union(self.detect_subtree_traits(i, args));
        if let Some(reason) = detected.first_unsupported() {
            // Only allocate/touch the bridge when an already-live layer degrades or to record the
            // explicit fallback diagnostic on the standard paint path.
            let bridge = self.ensure_present_bridge(false);
            bridge.frame_captures.push(CapturedLayer::Fallback {
                id: spec.id,
                traits: detected,
                reason,
            });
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
        let outer_clip_px = [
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
        let inst_start = self.instances.len();
        let surface_start = self.surfaces.len();
        let hit_start = self.hit.hits.len();
        let overlay_start = self.hit.overlay_hits.len();
        let shader_start = self.paint.element_shaders.len();
        let mask_start = self.paint.layer_masks.len();
        let material_start = self.paint.materials.len();

        let prefer_threaded = spec.prefer_threaded;
        let bridge = self.ensure_present_bridge(prefer_threaded);
        bridge.open_capture = Some(OpenRetainedCapture {
            node_index: i,
            root_node,
            spec,
            layer_depth: args.layer_depth,
            inst_start,
            surface_start,
            hit_start,
            overlay_start,
            shader_start,
            mask_start,
            material_start,
            base_bounds,
            base_clip,
            outer_clip_px,
            dpi_scale: s,
            early_traits: detected,
        });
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
            parent = self.tree.nodes[p].parent;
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
        let Some(cap) = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.take())
        else {
            return;
        };
        let slice = &self.instances[cap.inst_start..];
        let mut traits = cap.early_traits;
        if self.surfaces.len() > cap.surface_start {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
        }
        if self.paint.materials.len() > cap.material_start {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
        }
        if self.paint.element_shaders.len() > cap.shader_start
            || self.paint.layer_masks.len() > cap.mask_start
        {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
        }
        for inst in slice {
            match inst.kind() {
                Some(Kind::BackdropBlur) => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                Some(Kind::Layer) if inst.is_affine_layer() || inst.border[1] != 0.0 => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
                }
                Some(Kind::Layer) if inst.params[2] > 0.0 => {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                _ => {}
            }
            if !matches!(inst.kind(), Some(Kind::LayerEnd)) && inst.fade[3] != 0 {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
        }
        if let Some(reason) = traits.first_unsupported() {
            // Keep instances and hits intact in the standard paint path (zero double-draw).
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.frame_captures.push(CapturedLayer::Fallback {
                    id: cap.spec.id,
                    traits,
                    reason,
                });
            }
            return;
        }

        // Normalize outer ancestor clip edges to NO_CLIP before hashing and Arc sharing.
        let mut drained: Vec<crate::render::Instance> =
            self.instances.drain(cap.inst_start..).collect();
        normalize_outer_clip(&mut drained, cap.outer_clip_px);

        let drained_marks = if self.track_marks && self.marks.len() >= cap.inst_start {
            Some(self.marks.drain(cap.inst_start..).collect::<Vec<u32>>())
        } else {
            None
        };

        let base_scroll_offset = cap.spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset);
        let content_hash = hash_retained_content(
            cap.dpi_scale,
            cap.base_bounds,
            cap.base_clip,
            base_scroll_offset,
            &drained,
        );
        let pages_mask = glyph_pages_mask(&drained);

        // Drain retained subtree hits out of `self.hit.hits` so hit-testing reads exact
        // `PresentedFrame` geometry in global painter z-order (never stale base layout rects).
        let raw_hits: Vec<(rune_motion::NodeId, [f32; 4])> =
            self.hit.hits.drain(cap.hit_start..).collect();
        if self.hit.overlay_hits.len() > cap.overlay_start {
            self.hit.overlay_hits.truncate(cap.overlay_start);
        }
        self.hit.invalidate_grids();

        let bridge = self.paint.present.as_deref_mut().unwrap();
        let (key, instances, marks) = if let Some(prev) = bridge.prev_content(cap.spec.id)
            && prev.content_hash == content_hash
            && instances_bytes_eq(&prev.instances, &drained)
            && prev.marks.as_deref() == drained_marks.as_deref()
        {
            (prev.key, Arc::clone(&prev.instances), prev.marks.clone())
        } else {
            let key = bridge.alloc_content_key();
            (
                key,
                Arc::<[crate::render::Instance]>::from(drained),
                drained_marks.map(Arc::<[u32]>::from),
            )
        };

        let mut targets = Vec::with_capacity(raw_hits.len());
        for (node_id, rect) in raw_hits {
            let target = TargetId(node_id.0);
            let generation = bridge.target_generation_for(target);
            let local_rect = PresentRect::from_edges(
                rect[0] - cap.base_bounds.x + base_scroll_offset.x,
                rect[1] - cap.base_bounds.y + base_scroll_offset.y,
                rect[2] - cap.base_bounds.x + base_scroll_offset.x,
                rect[3] - cap.base_bounds.y + base_scroll_offset.y,
            );
            targets.push(RetainedTargetBinding {
                target,
                generation,
                node_id,
                local_rect,
            });
        }

        bridge.drained_z_slots.push(cap.inst_start);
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
                z_slot: cap.inst_start,
                hit_slot: cap.hit_start,
                overlay_slot: self.hit.overlay_hits.len(),
                overlay_occluders: Vec::new(),
                targets,
                glyph_pages_mask: pages_mask,
                content_hash,
            },
        });
    }

    /// Populates `overlay_occluders` from higher-z normal UI hits & overlay rects, commits all
    /// captured retained layers to the presenter, and composites the active `PresentedFrame` into
    /// `self.instances`.
    pub(in crate::runtime::paint) fn finish_retained_paint(&mut self) {
        if self.paint.present.is_none() || self.paint.is_snapshot() {
            return;
        }
        // Populate higher-z occluder rects on each captured eligible layer before moving captures.
        let n_captures = self
            .paint
            .present
            .as_deref()
            .map_or(0, |p| p.frame_captures.len());
        for idx in 0..n_captures {
            let (hit_slot, overlay_slot) = {
                let bridge = self.paint.present.as_deref().unwrap();
                match &bridge.frame_captures[idx] {
                    CapturedLayer::Eligible { content, .. } => {
                        (content.hit_slot, content.overlay_slot)
                    }
                    CapturedLayer::Fallback { .. } => continue,
                }
            };
            let mut occluders = Vec::new();
            for &(id, rect) in self.hit.hits.get(hit_slot..).unwrap_or(&[]) {
                if occluders.len() >= MAX_OVERLAY_OCCLUDERS {
                    break;
                }
                let Some(&node_i) = self.tree.node_index.get(&id) else {
                    continue;
                };
                if self.subtree_exiting(node_i)
                    || !self.allowed(node_i)
                    || self.tree.nodes[node_i].focus.hover_below
                {
                    continue;
                }
                let sr = self.hit_screen_rect(id, rect);
                let pr = PresentRect::from_edges(sr[0], sr[1], sr[2], sr[3]);
                if !pr.is_empty() && occluders.last() != Some(&pr) {
                    occluders.push(pr);
                }
            }
            for &ov in self.hit.overlay_hits.get(overlay_slot..).unwrap_or(&[]) {
                if occluders.len() >= MAX_OVERLAY_OCCLUDERS {
                    break;
                }
                let pr = PresentRect::from_edges(ov[0], ov[1], ov[2], ov[3]);
                if !pr.is_empty() && !occluders.contains(&pr) {
                    occluders.push(pr);
                }
            }
            if let Some(CapturedLayer::Eligible { content, .. }) = self
                .paint
                .present
                .as_deref_mut()
                .and_then(|p| p.frame_captures.get_mut(idx))
            {
                content.overlay_occluders = occluders;
            }
        }

        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let now_s = self.present_clock_s();
        let track_marks = self.track_marks;
        let Some(mut bridge) = self.paint.present.take() else {
            return;
        };
        let frame = bridge.commit_captures(vp, scale, now_s);
        if let Some(frame) = frame {
            bridge.save_base_and_composite(
                &frame,
                &mut self.instances,
                &mut self.marks,
                track_marks,
                self.surfaces.iter().map(|s| s.before_instance),
                self.paint.element_shaders.iter().map(|e| e.layer_instance),
                self.paint.layer_masks.iter().map(|m| m.layer_instance),
            );
            apply_composite_shifts(
                &bridge,
                &mut self.surfaces,
                &mut self.paint.element_shaders,
                &mut self.paint.layer_masks,
            );
        }
        self.paint.present = Some(bridge);
    }

    /// Advances presenter motion after `step_motion` without rebuilding `view()` or re-running
    /// `build()` when `idle_paint` skipped the full paint pass. Returns `true` while active motion
    /// remains so the frame loop keeps pacing until settled (0 wakeups once idle).
    pub(in crate::runtime) fn step_retained_present_after_motion(&mut self) -> bool {
        let Some(mut bridge) = self.paint.present.take() else {
            return false;
        };
        let already_built = bridge.take_built_this_frame();
        if !already_built && bridge.has_active_layers() {
            let now_s = if self.wall_start.is_none() {
                self.clock
            } else {
                bridge.wall_now_s()
            };
            if let Some(frame) = bridge.sample_or_latest(now_s)
                && Some(frame.frame_id) != bridge.last_composited_frame_id()
                && bridge.recomposite_from_base(
                    &frame,
                    &mut self.instances,
                    &mut self.marks,
                    self.track_marks,
                )
            {
                apply_composite_shifts(
                    &bridge,
                    &mut self.surfaces,
                    &mut self.paint.element_shaders,
                    &mut self.paint.layer_masks,
                );
                self.paint.keep.cycles.bump_paint();
                self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
                let pos = self.pointer.pos;
                self.paint.present = Some(bridge);
                if let Some((x, y)) = pos {
                    let _ = self.refresh_hover_for_build(x, y);
                }
                return self
                    .paint
                    .present
                    .as_deref()
                    .is_some_and(PresentBridge::is_animating);
            }
        }
        let animating = bridge.is_animating();
        self.paint.present = Some(bridge);
        animating
    }

    /// Re-composites the latest `PresentedFrame` straight into `self.instances` when the native
    /// host pulls a fresher background frame right before GPU upload.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn sync_retained_present_for_upload(&mut self) -> bool {
        let Some(mut bridge) = self.paint.present.take() else {
            return false;
        };
        let now_s = if self.wall_start.is_none() {
            self.clock
        } else {
            bridge.wall_now_s()
        };
        let changed = if bridge.has_active_layers()
            && let Some(frame) = bridge.sample_or_latest(now_s)
            && Some(frame.frame_id) != bridge.last_composited_frame_id()
            && bridge.recomposite_from_base(
                &frame,
                &mut self.instances,
                &mut self.marks,
                self.track_marks,
            ) {
            apply_composite_shifts(
                &bridge,
                &mut self.surfaces,
                &mut self.paint.element_shaders,
                &mut self.paint.layer_masks,
            );
            self.paint.keep.cycles.bump_paint();
            true
        } else {
            false
        };
        self.paint.present = Some(bridge);
        changed
    }

    /// Whether the window has live retained layers and therefore requests platform scanout
    /// confirmation (`false` with zero cost on ordinary windows).
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn wants_present_feedback(&self) -> bool {
        self.paint.has_active_retained_layers()
    }

    /// Whether any submitted retained frame is still awaiting a platform scanout timestamp.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_pending_present_confirmations(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::has_pending_confirmations)
    }

    /// Whether any eligible retained layer is currently live.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_active_retained_layers(&self) -> bool {
        self.paint.has_active_retained_layers()
    }

    /// Whether a newer `PresentedFrame` has not yet been composited into `self.instances`.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_uncomposited_retained_frame(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::has_uncomposited_frame)
    }

    /// Whether the lazy presenter still has active spring motion or scroll momentum.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn retained_present_animating(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::is_animating)
    }

    /// Next host wake deadline requested by `InlinePresenter`, or `None` when unused/idle.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant> {
        self.paint
            .present
            .as_deref()
            .and_then(PresentBridge::next_wake_deadline)
    }
}

/// Applies deterministic `z_slot` splice offsets from `bridge.base_*_offsets` so repeated
/// presenter-only re-composites never double-add insertion shifts.
fn apply_composite_shifts(
    bridge: &PresentBridge,
    surfaces: &mut [crate::native_surface::SurfaceDraw],
    shaders: &mut [crate::render::ElementShaderDraw],
    masks: &mut [crate::render::LayerMaskDraw],
) {
    for (surface, &base) in surfaces.iter_mut().zip(&bridge.base_surface_offsets) {
        surface.before_instance = bridge.shifts.offset_for(base);
    }
    for (shader, &base) in shaders.iter_mut().zip(&bridge.base_shader_offsets) {
        shader.layer_instance = bridge.shifts.offset_for(base);
    }
    for (mask, &base) in masks.iter_mut().zip(&bridge.base_mask_offsets) {
        mask.layer_instance = bridge.shifts.offset_for(base);
    }
}
