//! Paint-time capture, automatic Phase 1 eligibility detection, off-screen/scrolled-off culling
//! expansion, and zero-rebuild presenter re-composition for [`crate::El::retained_layer`].

use std::sync::Arc;

use rune_motion::Vec2;
use rune_paint::{Kind, NO_CLIP};

use super::state::PaintState;
use crate::present::{
    CapturedLayer, LayerTraits, OpenRetainedCapture, PresentBridge, PresentRect,
    RetainedLayerContent, RetainedTargetBinding, TargetId, glyph_pages_mask, hash_retained_content,
    instances_bytes_eq,
};
use crate::runtime::RuntimeCore;

mod fallback;
mod pose;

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
        self.present.as_deref().is_some_and(PresentBridge::has_active_layers)
    }

    /// Returns `true` while retained presentation is animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    pub(crate) fn has_busy_retained_layers(&self) -> bool {
        self.present.as_deref().is_some_and(PresentBridge::has_busy_layers)
    }

    /// Returns `true` when the presenter bridge is manually driven outside `El::retained_layer`.
    #[inline]
    pub(in crate::runtime::paint) fn has_manual_retained_layers(&self) -> bool {
        self.present.as_deref().is_some_and(PresentBridge::is_manual_active)
    }

    /// Eligible retained layers already captured during the current `build()`.
    #[inline]
    pub(in crate::runtime::paint) fn eligible_retained_capture_count(&self) -> usize {
        self.present.as_deref().map_or(0, PresentBridge::eligible_capture_count)
    }

    /// Returns `true` while `build()` is currently painting inside an open retained capture.
    #[inline]
    pub(in crate::runtime::paint) fn is_capturing_retained(&self) -> bool {
        self.present
            .as_deref()
            .is_some_and(|p| p.open_capture.is_some())
    }

    /// Expanded viewport cull rectangle in device pixels while capturing inside an open retained
    /// layer so scrolled-off rows inside `PopulatedRange` and off-screen drawers are not culled.
    #[inline]
    pub(in crate::runtime::paint) fn retained_capture_cull_px(&self) -> Option<[f32; 4]> {
        self.present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .map(|c| c.cull_rect_px)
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
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.begin_paint(
                &mut self.instances,
                &mut self.marks,
                &mut self.hit.overlay_hits,
            );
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

    /// Computes expanded device-pixel cull bounds covering either the scrollable `PopulatedRange`
    /// around `base_bounds` or open `NO_CLIP` (so off-screen drawers capture cleanly).
    fn compute_capture_cull_px(
        spec: &crate::present::RetainedLayerSpec,
        base_bounds: PresentRect,
        baked_offset: Vec2,
        scale: f32,
    ) -> [f32; 4] {
        let Some(sc) = spec.scroll else {
            return NO_CLIP;
        };
        let ox = base_bounds.x - baked_offset.x;
        let oy = base_bounds.y - baked_offset.y;
        let margin = 64.0 * scale;
        [
            (ox + sc.populated.min_x) * scale - margin,
            (oy + sc.populated.min_y) * scale - margin,
            (ox + sc.populated.max_x.max(sc.populated.min_x + base_bounds.w)) * scale + margin,
            (oy + sc.populated.max_y.max(sc.populated.min_y + base_bounds.h)) * scale + margin,
        ]
    }

    /// Opens capture for node `args.node_index` when it carries `El::retained_layer`.
    ///
    /// Sets `clip` and `pinh_clip` to `NO_CLIP` so outer viewport/ancestor clipping never pollutes
    /// inner node clips or drops scrolled-off rows / off-screen drawers at capture time.
    /// Ineligible subtrees still open in `early_fallback` mode so closing applies live translation,
    /// scroll offset, outer clip, and isolated opacity seamlessly.
    pub(in crate::runtime::paint) fn maybe_open_retained_layer(
        &mut self,
        args: RetainedOpenArgs,
        clip: &mut [f32; 4],
        pinh_clip: &mut [f32; 4],
        visible: &mut bool,
    ) {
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
        // Nested retained layers inside an already-open retained capture stay inside the outer
        // subtree and emit a fallback advisory without double-opening.
        if self.paint.is_capturing_retained() {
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
        let baked_offset = self.baked_scroll_offset_for_capture(root_node, &spec);
        let cull_rect_px = Self::compute_capture_cull_px(&spec, base_bounds, baked_offset, s);

        let mut detected = spec.traits.union(self.detect_subtree_traits(i, args));
        let duplicate_id = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.has_captured_id(spec.id));
        if duplicate_id {
            detected = detected.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        let early_fallback = detected.first_unsupported();

        // Open outer clip to NO_CLIP for capture (and re-clip strictly at composite or fallback).
        *clip = NO_CLIP;
        *pinh_clip = NO_CLIP;
        if !*visible
            && args.r_exact[2] >= cull_rect_px[0]
            && args.r_exact[0] <= cull_rect_px[2]
            && args.r_exact[3] >= cull_rect_px[1]
            && args.r_exact[1] <= cull_rect_px[3]
        {
            *visible = true;
            self.paint.seen[i] = true;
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

        self.paint.keep.cycles.begin_retained_capture();
        let prefer_threaded = early_fallback.is_none() && spec.prefer_threaded;
        let bridge = self.ensure_present_bridge(prefer_threaded);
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
            early_traits: detected,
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
        let Some(cap) = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.take())
        else {
            return;
        };
        let mut traits = cap.early_traits;
        if let Some(reason) = cap.early_fallback {
            self.paint.keep.cycles.end_retained_capture();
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
            // Reject both soft-clip fades (`fade[0..3]`) and rounded clips (`fade[3]`).
            if !matches!(inst.kind(), Some(Kind::LayerEnd)) && inst.fade != [0; 4] {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
        }
        if let Some(reason) = traits.first_unsupported() {
            self.paint.keep.cycles.end_retained_capture();
            self.apply_retained_fallback(cap, traits, reason);
            return;
        }
        self.paint.keep.cycles.end_retained_capture();

        // Outer ancestor clip entered as NO_CLIP, so every closed clip edge here is a real inner
        // rectangular clip authored inside the subtree — keep all inner clips intact!
        let drained: Vec<crate::render::Instance> = self.instances.drain(inst_start..).collect();
        let drained_marks = if self.track_marks && self.marks.len() >= inst_start {
            Some(self.marks.drain(inst_start..).collect::<Vec<u32>>())
        } else {
            None
        };

        let base_scroll_offset = self.baked_scroll_offset_for_capture(cap.root_node, &cap.spec);
        let painted_coverage = self.compute_painted_coverage(&cap, base_scroll_offset, &drained);
        let content_hash = hash_retained_content(
            cap.dpi_scale,
            cap.base_bounds,
            cap.base_clip,
            base_scroll_offset,
            &drained,
        );
        let pages_mask = glyph_pages_mask(&drained);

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
        let raw_hits: Vec<(rune_motion::NodeId, [f32; 4])> =
            self.hit.hits.drain(hit_start..).collect();
        let wheel_targets: Vec<(rune_motion::NodeId, PresentRect)> = self
            .hit
            .wheel_hits
            .drain(wheel_start..)
            .map(|(id, r)| (id, to_local_rect(r)))
            .collect();
        let help_targets: Vec<(rune_motion::NodeId, PresentRect, usize, Option<usize>)> = self
            .hit
            .help_hits
            .drain(help_start..)
            .map(|(id, r, seq, link)| (id, to_local_rect(r), seq.saturating_sub(hit_start), link))
            .collect();
        let overlay_local_rects: Vec<PresentRect> = self
            .hit
            .overlay_hits
            .drain(overlay_start..)
            .map(to_local_rect)
            .collect();
        self.hit.invalidate_grids();

        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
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
            targets.push(RetainedTargetBinding {
                target,
                generation,
                node_id,
                local_rect: to_local_rect(rect),
            });
        }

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
                overlay_slot: self.hit.overlay_hits.len(),
                overlay_occluders: Vec::new(),
                occluders_overflowed: false,
                targets,
                wheel_targets,
                help_targets,
                overlay_local_rects,
                glyph_pages_mask: pages_mask,
                painted_coverage,
                content_hash,
            }),
        });
    }

    /// Populates `overlay_occluders` topmost-first (fail-closed past 512), commits all captured
    /// retained layers to the presenter, and composites the active `PresentedFrame` into
    /// `self.instances` and live `.hit()` `self.hit.overlay_hits`.
    pub(in crate::runtime::paint) fn finish_retained_paint(&mut self) {
        if self.paint.present.is_none() || self.paint.is_snapshot() {
            return;
        }
        self.populate_overlay_occluders();

        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let now_s = self.present_clock_s();
        let track_marks = self.track_marks;
        let Some(mut bridge) = self.paint.present.take() else {
            return;
        };
        let frame = bridge.commit_captures(vp, scale, now_s);
        if bridge.contents.is_empty() {
            bridge.clear_base_stream();
        } else if let Some(mut frame) = frame {
            self.sync_viewport_scroll_offsets_after_commit(&mut bridge, &mut frame, now_s);
            bridge.save_base_and_composite(
                &frame,
                &mut self.instances,
                &mut self.marks,
                &mut self.hit.overlay_hits,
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
            self.paint.keep.cycles.apply_retained_shifts(&bridge.shifts);
        }
        self.paint.present = Some(bridge);
    }

    #[inline]
    pub(super) fn has_post_composite_overlays(&self) -> bool {
        !self.motion.flights().is_empty()
            || !self.motion.flying.is_empty()
            || crate::app_drag::peek_global().is_some()
    }

    /// Advances presenter motion after `step_motion` without rebuilding `view()` or re-running
    /// `build()` when `idle_paint` skipped the full paint pass (unless a text flight or in-app
    /// drag preview must paint above the composed stream).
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
            {
                if self.has_post_composite_overlays() || !self.paint.host_dot_cycles.is_empty() {
                    self.paint.present = Some(bridge);
                    self.build();
                    return self.paint.present.as_deref().is_some_and(PresentBridge::is_animating);
                }
                let prev_fp = bridge.shifts.fingerprint();
                if bridge.recomposite_from_base(
                    &frame, &mut self.instances, &mut self.marks, &mut self.hit.overlay_hits, self.track_marks,
                ) {
                    apply_composite_shifts(&bridge, &mut self.surfaces, &mut self.paint.element_shaders, &mut self.paint.layer_masks);
                    self.paint.keep.cycles.bump_paint();
                    if bridge.shifts.fingerprint() != prev_fp { self.paint.keep.cycles.mark_retained_conflict(); }
                    self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
                    let pos = self.pointer.pos;
                    self.paint.present = Some(bridge);
                    if let Some((x, y)) = pos { self.refresh_hover_for_build(x, y); }
                    return self.paint.present.as_deref().is_some_and(PresentBridge::is_animating);
                }
                self.paint.present = Some(bridge);
                self.paint.keep.off_once = true;
                self.build();
                return self.paint.present.as_deref().is_some_and(PresentBridge::is_animating);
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
        if self.has_post_composite_overlays() || self.commit.relayout { return false; }
        let Some(mut bridge) = self.paint.present.take() else { return false };
        let now_s = if self.wall_start.is_none() { self.clock } else { bridge.wall_now_s() };
        if bridge.has_active_layers()
            && let Some(frame) = bridge.sample_or_latest(now_s)
            && Some(frame.frame_id) != bridge.last_composited_frame_id()
        {
            if !self.paint.host_dot_cycles.is_empty() && self.tree.built && self.tree.built_matches() {
                self.paint.present = Some(bridge);
                self.build();
                return true;
            }
            let prev_fp = bridge.shifts.fingerprint();
            if bridge.recomposite_from_base(
                &frame, &mut self.instances, &mut self.marks, &mut self.hit.overlay_hits, self.track_marks,
            ) {
                apply_composite_shifts(&bridge, &mut self.surfaces, &mut self.paint.element_shaders, &mut self.paint.layer_masks);
                self.paint.keep.cycles.bump_paint();
                if bridge.shifts.fingerprint() != prev_fp { self.paint.keep.cycles.mark_retained_conflict(); }
                self.paint.present = Some(bridge);
                return true;
            }
            if self.tree.built && self.tree.built_matches() {
                self.paint.present = Some(bridge);
                self.paint.keep.off_once = true;
                self.build();
                return true;
            }
        }
        self.paint.present = Some(bridge);
        false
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

    /// Whether retained presentation is currently animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_busy_retained_layers(&self) -> bool {
        self.paint.has_busy_retained_layers()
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
/// presenter-only re-composites never double-add shifts and videos emitted immediately before a
/// retained layer (`surface_idx < surface_slot`) stay behind it.
fn apply_composite_shifts(
    bridge: &PresentBridge,
    surfaces: &mut [crate::native_surface::SurfaceDraw],
    shaders: &mut [crate::render::ElementShaderDraw],
    masks: &mut [crate::render::LayerMaskDraw],
) {
    for (idx, (surface, &base)) in surfaces
        .iter_mut()
        .zip(&bridge.base_surface_offsets)
        .enumerate()
    {
        surface.before_instance = bridge.shifts.surface_offset_for(idx, base);
    }
    for (shader, &base) in shaders.iter_mut().zip(&bridge.base_shader_offsets) {
        shader.layer_instance = bridge.shifts.offset_for(base);
    }
    for (mask, &base) in masks.iter_mut().zip(&bridge.base_mask_offsets) {
        mask.layer_instance = bridge.shifts.offset_for(base);
    }
}
