//! Seamless fallback pose application and topmost-first fail-closed `overlay_occluders`
//! collection for [`crate::El::retained_layer`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_paint::{Blend, ClipCurve, Instance, Kind, LayerSpec};

#[doc(hidden)] pub mod fresh_paint;
#[doc(hidden)] pub mod traits;
#[doc(hidden)] pub use fresh_paint::BakedRetainedFallback;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use fresh_paint::repack_fade_for_clip;

use crate::present::{
    CapturedLayer, FallbackReason, LayerTraits, MAX_OVERLAY_OCCLUDERS, OpenRetainedCapture,
    PresentRect, intersect_instance_clip,
};
use crate::runtime::RuntimeCore;
use crate::runtime::paint::pixel_snap;

impl PaintStateRetainedFallbackExt for crate::runtime::paint::state::PaintState {
    /// Returns `true` when any host/offscreen effect side-table holds entries whose instance
    /// indices are not re-based by `apply_composite_shifts` during presenter-only re-composition.
    #[inline]
    fn has_untracked_recomposite_effects(&self) -> bool {
        !self.host_dot_cycles.is_empty()
            || !self.host_carets.is_empty()
            || !self.layer_drop_shadows.is_empty()
            || !self.layer_motion_blurs.is_empty()
            || !self.layer_scroll_fade_blurs.is_empty()
            || !self.backdrop_filters.is_empty()
            || !self.effect_backdrops.is_empty()
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateRetainedFallbackExt {
    fn has_untracked_recomposite_effects(&self) -> bool;
}

impl PaintRetainedFallbackCoreExt for RuntimeCore {
    /// Populates `overlay_occluders` topmost-first (fail-closed past 512), commits all captured
    /// retained layers to the presenter, and composites the active `PresentedFrame` into
    /// `self.instances` and live `.hit()` `self.hit.overlay_hits`.
    #[cold] #[inline(never)] fn finish_retained_paint_impl(&mut self) {
        if !crate::present::PresentBridge::ENABLED
            || self.paint.present.is_none()
            || self.paint.is_snapshot()
        {
            return;
        }
        self.certify_captured_scroll_chrome();
        self.populate_overlay_occluders();

        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let now_s = self.present_clock_s();
        let track_marks = self.track_marks;
        let Some(mut bridge) = self.paint.present.take() else {
            return;
        };
        let had_lazy_rearm = bridge.wants_lazy_pose_arm();
        let keep_rearm = self.should_preserve_gesture_rearm_on_empty(&bridge, had_lazy_rearm);
        let preserve_scroll = std::mem::take(&mut self.paint.keep.or_insert().retained.preserve_scroll_on_next_commit);
        let frame = bridge.commit_captures(vp, scale, now_s);
        if bridge.contents.is_empty() {
            bridge.clear_base_stream();
            if keep_rearm {
                bridge.request_same_gesture_rearm();
            }
            self.clear_active_retained_upload_sig();
        } else if let Some(mut frame) = frame {
            if !preserve_scroll {
                self.sync_viewport_scroll_offsets_after_commit(&mut bridge, &mut frame, now_s);
            }
            bridge.save_base_and_composite(
                &frame,
                &mut self.instances,
                &mut self.marks,
                &mut self.hit.overlay_hits,
                track_marks,
                {
                    #[cfg(feature = "media")]
                    {
                        self.surfaces.iter().map(|s| s.before_instance)
                    }
                    #[cfg(not(feature = "media"))]
                    {
                        std::iter::empty::<u32>()
                    }
                },
                self.paint.element_shaders.iter().map(|e| e.layer_instance),
                self.paint.layer_masks.iter().map(|m| m.layer_instance),
            );
            apply_composite_shifts(
                &bridge,
                &mut self.surfaces,
                &mut self.paint.element_shaders,
                &mut self.paint.layer_masks,
            );
            for ds in &mut self.paint.layer_drop_shadows {
                ds.layer_instance = bridge.shifts.offset_for(ds.layer_instance);
            }
            for mb in &mut self.paint.layer_motion_blurs {
                mb.layer_instance = bridge.shifts.offset_for(mb.layer_instance);
            }
            for sfb in &mut self.paint.layer_scroll_fade_blurs {
                shift_scroll_fade_blur_for_splice(sfb, &bridge.shifts, &mut self.instances);
            }
            for bf in &mut self.paint.backdrop_filters {
                bf.instance = bridge.shifts.offset_for(bf.instance);
            }
            for eb in &mut self.paint.effect_backdrops {
                eb.at = bridge.shifts.offset_for(eb.at);
            }
            self.preserve_gesture_rearm_after_splice(&mut bridge, had_lazy_rearm);
            self.record_active_retained_upload_sig(&bridge, &frame);
            self.apply_retained_cycle_shifts(&bridge, &frame);
        } else {
            self.clear_active_retained_upload_sig();
        }
        self.paint.present = Some(bridge);
        self.sync_captured_drawn_rects_latest();
    }

    /// Applies the layer's live fallback translation, scroll offset, outer rectangular clip, and
    /// isolated group opacity onto standard-painted instances, surfaces, shaders, masks, hits, and
    /// `drawn` rects so falling back mid-scroll or at `opacity == 0.0` never jumps or flashes.
    fn apply_retained_fallback(
        &mut self,
        cap: OpenRetainedCapture,
        traits: LayerTraits,
        reason: FallbackReason,
    ) {
        // Stationary real scrollports (`fixed_viewport_box` or pass-through `traits.is_eligible()`)
        // already baked the live `ScrollState` offset into `self.instances[inst_start..]`; use an
        // identity pose so fallback never double-applies a prior capture's relative `scroll_delta`.
        let pose = if traits.is_eligible() || cap.fixed_viewport_box {
            super::passthrough::IDENTITY_FALLBACK_POSE
        } else {
            self.paint
                .present
                .as_deref()
                .map(|b| b.fallback_pose_for(&cap.spec))
                .unwrap_or(crate::present::FallbackPose {
                    translation: cap.spec.translation,
                    opacity: cap.spec.opacity,
                    scroll_delta: rune_motion::Vec2::ZERO,
                    force_isolated: cap.spec.force_isolated || cap.spec.opacity < 1.0 - 1e-4,
                    has_active_motion: false,
                })
        };
        let s = cap.dpi_scale;
        let dx_pt = pose.translation.x - pose.scroll_delta.x;
        let dy_pt = pose.translation.y - pose.scroll_delta.y;
        let inst_start = cap.inst_start.min(self.instances.len());
        let baked_gliding = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|b| b.open_fallback_baked.take())
            .filter(|&(node_idx, _, _, _)| node_idx == cap.node_index)
            .map(|(_, gliding, _, _)| gliding);
        let (dx_px, dy_px, subpx_motion, shifted_bounds) = if let Some(gliding) = baked_gliding {
            // Pose translation/scroll was freshly painted through `RigidGlide` in `build()`:
            // keep true eased coordinates intact without post-hoc slice translation or rounding.
            (0.0, 0.0, gliding, cap.base_bounds)
        } else {
            let mut has_atlas_glyph = false;
            let mut has_triangle = false;
            for inst in &self.instances[inst_start..] {
                match inst.kind() {
                    Some(Kind::Triangle) => has_triangle = true,
                    Some(Kind::Glyph) if inst.radii[3] == 0.0 => has_atlas_glyph = true,
                    _ => {}
                }
            }
            let has_unshiftable_shape = self.paint.fast.get().is_some_and(|fast| fast.retained_unshiftable_shape)
                || self.subtree_has_unshiftable_shape(cap.node_index);
            let n = &self.tree.nodes[cap.node_index];
            let has_own_rigid_owner = n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some();
            let mut snap_off = n.vis_flags.no_pixel_snap();
            if !snap_off {
                let mut cur = n.parent();
                while let Some(p) = cur {
                    if self.tree.nodes[p].vis_flags.no_pixel_snap() {
                        snap_off = true;
                        break;
                    }
                    cur = self.tree.nodes[p].parent();
                }
            }
            let parent_rigid = self.paint.fast.get().map_or([0.0; 2], |fast| fast.retained_parent_rigid);
            let has_scroll_delta = pose.scroll_delta != rune_motion::Vec2::ZERO;
            let raw_dx_px = dx_pt * s;
            let raw_dy_px = dy_pt * s;
            let is_frac = (raw_dx_px - raw_dx_px.round()).abs() >= pixel_snap::RIGID_EPS
                || (raw_dy_px - raw_dy_px.round()).abs() >= pixel_snap::RIGID_EPS;
            let has_shift = is_frac || raw_dx_px.round() != 0.0 || raw_dy_px.round() != 0.0;
            let has_unquantized_tri = has_triangle
                && (self.paint.fast.get().is_some_and(|fast| fast.retained_unquantized_tri)
                    || self.paint.keep.or_init().subtree_shift_vis_cleared(cap.node_index)
                    || self.subtree_has_unquantized_shape_ops(cap.node_index));
            let bounds = PresentRect::new(
                cap.base_bounds.x + pose.translation.x,
                cap.base_bounds.y + pose.translation.y,
                cap.base_bounds.w,
                cap.base_bounds.h,
            );
            let scroll_key = rune_motion::NodeId(cap.root_node.0 | (1u64 << 63));
            let fade_margin = if is_frac
                || self.paint.pixel_snap.or_init().has_active_rigid(cap.root_node)
                || self.paint.pixel_snap.or_init().has_active_rigid(scroll_key)
            {
                1.5
            } else {
                0.0
            };
            let approx_eff_clip_px = if cap.spec.scroll.is_some() {
                let snap_edge = |v: f32| if fade_margin > 0.0 { v } else { v.round() };
                [
                    cap.outer_clip_px[0].max(snap_edge(bounds.x * s)),
                    cap.outer_clip_px[1].max(snap_edge(bounds.y * s)),
                    cap.outer_clip_px[2].min(snap_edge(bounds.right() * s)),
                    cap.outer_clip_px[3].min(snap_edge(bounds.bottom() * s)),
                ]
            } else {
                cap.outer_clip_px
            };
            let approx_clip_empty = approx_eff_clip_px[2] <= approx_eff_clip_px[0]
                || approx_eff_clip_px[3] <= approx_eff_clip_px[1];
            let needs_retry_for_fade = pose.opacity > 0.0
                && !approx_clip_empty
                && fresh_paint::slice_fade_needs_fresh_paint(
                    &self.instances[inst_start..],
                    raw_dx_px,
                    raw_dy_px,
                    fade_margin,
                    approx_eff_clip_px,
                    self.paint.fast.get().map_or([0.0; 4], |fast| fast.retained_outer_fade),
                    self.paint.fast.get().map_or([0.0; 4], |fast| fast.retained_outer_fade_origin),
                );
            let needs_retry_for_rigid = is_frac
                && !snap_off
                && (parent_rigid != [0.0; 2]
                    || (has_scroll_delta
                        && (has_own_rigid_owner || pose.translation != rune_motion::Vec2::ZERO)));
            // Match `shift.rs` and `cycle/scroll.rs`: reject slice replay when the fallback slice
            // would tighten an active fade edge without its unquantized origin, contains
            // unquantized / expanded-stroke or gradient triangles under ANY nonzero shift (integer
            // or fractional — since `f32` vertex addition is not associative across exponent
            // binades), or contains an atlas glyph mask, an unshiftable shape, active
            // `pixel_snap.easing()`, or coupled parent/scroll rigid offsets under a fractional
            // pose.
            if (needs_retry_for_fade
                || (has_shift && has_unquantized_tri)
                || (is_frac
                    && (has_atlas_glyph
                        || self.paint.pixel_snap.or_init().easing()
                        || has_unshiftable_shape
                        || needs_retry_for_rigid)))
                && let Some(bridge) = self.paint.present.as_deref_mut()
                && !bridge
                    .fallback_fresh_ids
                    .iter()
                    .any(|&(id, _)| id == cap.spec.id)
            {
                bridge.fallback_fresh_ids.push((cap.spec.id, reason));
                bridge.retry_fallback_build = true;
                return;
            }
            let (dx, dy, subpx) = if snap_off {
                (raw_dx_px, raw_dy_px, is_frac)
            } else if !has_scroll_delta && !has_own_rigid_owner && parent_rigid == [0.0; 2] {
                // Step `RigidGlide` identically to `maybe_prepare_retained_fallback_paint` so
                // static vector layers crossing half-pixel edges (e.g. 0.49 -> 0.51 px) ease
                // smoothly and match fresh paint coordinates instead of snap-jumping 1 px.
                if pose.translation != rune_motion::Vec2::ZERO
                    || self.paint.pixel_snap.or_init().has_active_rigid(cap.root_node)
                {
                    let raw = [
                        pixel_snap::quantize_px(pose.translation.x * s),
                        pixel_snap::quantize_px(pose.translation.y * s),
                    ];
                    let was_eligible_moving = self
                        .paint
                        .present
                        .as_deref()
                        .and_then(|b| b.latest_frame())
                        .is_some_and(|f| f.layer(cap.spec.id).is_some_and(|l| l.has_active_motion));
                    if was_eligible_moving && !self.paint.pixel_snap.or_init().has_rigid_track(cap.root_node)
                    {
                        self.paint.pixel_snap.or_insert().seed_moving_rigid(cap.root_node, raw);
                    }
                    let moving = [
                        pose.has_active_motion && pose.translation.x != 0.0,
                        pose.has_active_motion && pose.translation.y != 0.0,
                    ];
                    let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide(
                        cap.root_node,
                        raw,
                        moving,
                        [false, false],
                        true,
                    );
                    let eff = pixel_snap::rigid_shift_px(raw, corr, gliding);
                    (eff[0], eff[1], gliding[0] || gliding[1])
                } else {
                    (0.0, 0.0, false)
                }
            } else if has_scroll_delta
                && pose.translation == rune_motion::Vec2::ZERO
                && !has_own_rigid_owner
                && parent_rigid == [0.0; 2]
            {
                let raw = [
                    pixel_snap::quantize_px(-pose.scroll_delta.x * s),
                    pixel_snap::quantize_px(-pose.scroll_delta.y * s),
                ];
                let moving = [
                    pose.has_active_motion && pose.scroll_delta.x != 0.0,
                    pose.has_active_motion && pose.scroll_delta.y != 0.0,
                ];
                let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide(
                    scroll_key,
                    raw,
                    moving,
                    [false, false],
                    true,
                );
                let eff = pixel_snap::rigid_shift_px(raw, corr, gliding);
                (eff[0], eff[1], gliding[0] || gliding[1])
            } else {
                let subpx = pose.has_active_motion && is_frac;
                let (dx, dy) = if subpx {
                    (raw_dx_px, raw_dy_px)
                } else {
                    (raw_dx_px.round(), raw_dy_px.round())
                };
                (dx, dy, subpx)
            };
            (dx, dy, subpx, bounds)
        };
        let dx_pt_snapped = dx_px / s;
        let dy_pt_snapped = dy_px / s;
        let eff_clip_px = if cap.spec.scroll.is_some() && baked_gliding.is_none() {
            let snap_edge = |v: f32| if subpx_motion { v } else { v.round() };
            [
                cap.outer_clip_px[0].max(snap_edge(shifted_bounds.x * s)),
                cap.outer_clip_px[1].max(snap_edge(shifted_bounds.y * s)),
                cap.outer_clip_px[2].min(snap_edge(shifted_bounds.right() * s)),
                cap.outer_clip_px[3].min(snap_edge(shifted_bounds.bottom() * s)),
            ]
        } else {
            cap.outer_clip_px
        };
        let eff_clip_pt = [
            eff_clip_px[0] / s,
            eff_clip_px[1] / s,
            eff_clip_px[2] / s,
            eff_clip_px[3] / s,
        ];
        let clip_empty = eff_clip_px[2] <= eff_clip_px[0] || eff_clip_px[3] <= eff_clip_px[1];
        if pose.opacity <= 0.0 || clip_empty {
            self.instances.truncate(inst_start);
            self.paint.truncate_selection_rects(inst_start);
            if self.track_marks && self.marks.len() > inst_start {
                self.marks.truncate(inst_start);
            }
            self.surfaces
                .truncate(cap.surface_start.min(self.surfaces.len()));
            self.paint
                .element_shaders
                .truncate(cap.shader_start.min(self.paint.element_shaders.len()));
            self.paint
                .layer_masks
                .truncate(cap.mask_start.min(self.paint.layer_masks.len()));
            self.paint
                .layer_motion_blurs
                .retain(|mb| (mb.layer_instance as usize) < inst_start);
            self.paint
                .layer_scroll_fade_blurs
                .retain(|sfb| (sfb.layer_instance as usize) < inst_start);
            self.paint
                .layer_drop_shadows
                .retain(|ds| (ds.layer_instance as usize) < inst_start);
            self.paint
                .backdrop_filters
                .retain(|bf| (bf.instance as usize) < inst_start);
            self.paint
                .effect_backdrops
                .retain(|eb| (eb.at as usize) < inst_start);
            self.paint
                .materials
                .truncate(cap.material_start.min(self.paint.materials.len()));
            self.hit
                .hits
                .truncate(cap.hit_start.min(self.hit.hits.len()));
            self.hit
                .wheel_hits
                .truncate(cap.wheel_start.min(self.hit.wheel_hits.len()));
            self.hit
                .help_hits
                .truncate(cap.help_start.min(self.hit.help_hits.len()));
            self.hit
                .drop_hits
                .truncate(cap.drop_start.min(self.hit.drop_hits.len()));
            self.hit
                .overlay_hits
                .truncate(cap.overlay_start.min(self.hit.overlay_hits.len()));
            self.hit.invalidate_grids();
        } else {
            let (outer_fade, outer_fade_origin) = self
                .paint
                .fast
                .get()
                .map_or(([0.0; 4], [0.0; 4]), |fast| (fast.retained_outer_fade, fast.retained_outer_fade_origin));
            for inst in &mut self.instances[inst_start..] {
                if !matches!(inst.kind(), Some(Kind::LayerEnd)) {
                    if dx_px != 0.0 || dy_px != 0.0 {
                        inst.translate(dx_px, dy_px);
                    }
                    let prev_clip = inst.clip;
                    let next_clip = intersect_instance_clip(prev_clip, eff_clip_px);
                    if next_clip != prev_clip {
                        if !fresh_paint::repack_fade_for_clip(
                            inst,
                            prev_clip,
                            next_clip,
                            outer_fade,
                            outer_fade_origin,
                        ) && let Some(bridge) = self.paint.present.as_deref_mut()
                            && !bridge
                                .fallback_fresh_ids
                                .iter()
                                .any(|&(id, _)| id == cap.spec.id)
                        {
                            bridge.fallback_fresh_ids.push((cap.spec.id, reason));
                            bridge.retry_fallback_build = true;
                            return;
                        }
                        inst.clip = next_clip;
                    }
                }
            }
            #[cfg(feature = "media")]
            let surf_start = cap.surface_start.min(self.surfaces.len());
            let shader_start = cap.shader_start.min(self.paint.element_shaders.len());
            let mask_start = cap.mask_start.min(self.paint.layer_masks.len());
            #[cfg(feature = "media")]
            for surf in &mut self.surfaces[surf_start..] {
                surf.rect[0] += dx_px;
                surf.rect[1] += dy_px;
                surf.clip = intersect_instance_clip(
                    [
                        surf.clip[0] + dx_px,
                        surf.clip[1] + dy_px,
                        surf.clip[2] + dx_px,
                        surf.clip[3] + dy_px,
                    ],
                    eff_clip_px,
                );
            }
            if dx_px != 0.0 || dy_px != 0.0 {
                macro_rules! shift_draws {
                    ($draws:expr) => {
                        for d in $draws {
                            d.translate(dx_px, dy_px);
                            if let Some(m) = self.instances.get_mut(d.layer_instance as usize) {
                                m.uv = crate::render::pack_u64_f32(d.state_hash);
                            }
                        }
                    };
                }
                shift_draws!(&mut self.paint.element_shaders[shader_start..]);
                shift_draws!(&mut self.paint.layer_masks[mask_start..]);
                shift_draws!(
                    self.paint
                        .layer_motion_blurs
                        .iter_mut()
                        .filter(|mb| mb.layer_instance as usize >= inst_start)
                );
                shift_draws!(
                    self.paint
                        .layer_scroll_fade_blurs
                        .iter_mut()
                        .filter(|sfb| sfb.layer_instance as usize >= inst_start)
                );
                shift_draws!(
                    self.paint
                        .layer_drop_shadows
                        .iter_mut()
                        .filter(|ds| ds.layer_instance as usize >= inst_start)
                );
            }
            let isolate_opacity = (pose.opacity < 1.0 - 1e-4 || pose.force_isolated)
                && (self.instances.len() > inst_start || self.surfaces.len() > cap.surface_start);
            if isolate_opacity {
                let bounds_px = [
                    (shifted_bounds.x * s).round(),
                    (shifted_bounds.y * s).round(),
                    (shifted_bounds.w * s).round(),
                    (shifted_bounds.h * s).round(),
                ];
                let begin = Instance::begin_layer(
                    bounds_px,
                    eff_clip_px,
                    LayerSpec {
                        opacity: pose.opacity.clamp(0.0, 1.0),
                        blend: Blend::SourceOver,
                        blur: 0.0,
                        clip_radius: 0.0,
                        clip_curve: ClipCurve::Circular,
                    },
                );
                self.instances.insert(inst_start, begin);
                self.instances.push(Instance::end_layer());
                self.paint.shift_selection_rect_indices_from(inst_start, 1);
                if self.track_marks && self.marks.len() >= inst_start {
                    let root_mark = self.marks.get(inst_start).copied().unwrap_or(0);
                    self.marks.insert(inst_start, root_mark);
                    self.marks.push(root_mark);
                }
                #[cfg(feature = "media")]
                for surf in &mut self.surfaces[surf_start..] {
                    surf.before_instance = surf.before_instance.saturating_add(1);
                }
                for sh in &mut self.paint.element_shaders[shader_start..] {
                    sh.layer_instance = sh.layer_instance.saturating_add(1);
                }
                for mask in &mut self.paint.layer_masks[mask_start..] {
                    mask.layer_instance = mask.layer_instance.saturating_add(1);
                }
                for mb in &mut self.paint.layer_motion_blurs {
                    if mb.layer_instance as usize >= inst_start {
                        mb.layer_instance = mb.layer_instance.saturating_add(1);
                    }
                }
                for sfb in &mut self.paint.layer_scroll_fade_blurs {
                    let prev_hash = sfb.state_hash;
                    let shifted = sfb.layer_instance >= inst_start as u32;
                    sfb.shift_instances_from(inst_start as u32, 1);
                    if (shifted || sfb.state_hash != prev_hash)
                        && let Some(m) = self.instances.get_mut(sfb.layer_instance as usize)
                    {
                        m.uv = crate::render::pack_u64_f32(sfb.state_hash);
                    }
                }
                for ds in &mut self.paint.layer_drop_shadows {
                    ds.shift_instances_from(inst_start as u32, 1);
                }
                for bf in &mut self.paint.backdrop_filters {
                    if bf.instance as usize >= inst_start {
                        bf.instance = bf.instance.saturating_add(1);
                    }
                }
                for eb in &mut self.paint.effect_backdrops {
                    if eb.at as usize >= inst_start {
                        eb.at = eb.at.saturating_add(1);
                    }
                }
            }
            // Shift & re-clip all standard hit lists inside the fallback subtree.
            let shift_clip = |r: [f32; 4]| -> Option<[f32; 4]> {
                let x0 = (r[0] + dx_pt_snapped).max(eff_clip_pt[0]);
                let y0 = (r[1] + dy_pt_snapped).max(eff_clip_pt[1]);
                let x1 = (r[2] + dx_pt_snapped).min(eff_clip_pt[2]);
                let y1 = (r[3] + dy_pt_snapped).min(eff_clip_pt[3]);
                (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
            };
            retain_shifted_pairs(&mut self.hit.hits, cap.hit_start, shift_clip);
            retain_shifted_pairs(&mut self.hit.wheel_hits, cap.wheel_start, shift_clip);
            retain_shifted_help(&mut self.hit.help_hits, cap.help_start, shift_clip);
            retain_shifted_drop(&mut self.hit.drop_hits, cap.drop_start, shift_clip);
            retain_shifted_rects(&mut self.hit.overlay_hits, cap.overlay_start, shift_clip);
            if dx_pt_snapped != 0.0 || dy_pt_snapped != 0.0 {
                let n_nodes = self.tree.nodes.len();
                let start_j =
                    if cap.fixed_viewport_box && pose.translation == rune_motion::Vec2::ZERO {
                        cap.node_index + 1
                    } else {
                        cap.node_index
                    };
                let mut drawn_changed = false;
                for j in start_j..n_nodes {
                    if j > cap.node_index && !self.is_descendant_of(j, cap.node_index) {
                        break;
                    }
                    if let Some(d) = self.paint.drawn.get_mut(j) {
                        d[0] += dx_pt_snapped;
                        d[1] += dy_pt_snapped;
                        drawn_changed = true;
                    }
                }
                if drawn_changed {
                    self.paint.bump_drawn_gen();
                }
            }
            self.hit.invalidate_grids();
        }

        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.frame_captures.push(CapturedLayer::Fallback {
                id: cap.spec.id,
                traits,
                reason,
                pose,
                duplicate_id: cap.duplicate_id,
            });
        }
    }

    /// Populates higher-z `overlay_occluders` for each eligible captured layer **topmost-first**
    /// (prioritizing `overlay_hits` popovers/portals/`.hit()` covers before normal `hits`) and
    /// sets `occluders_overflowed = true` (fail-closed) if distinct rects exceed `512`.
    fn populate_overlay_occluders(&mut self) {
        let n_captures = self
            .paint
            .present
            .as_deref()
            .map_or(0, |p| p.frame_captures.len());
        for idx in 0..n_captures {
            let (hit_slot, overlay_slot, mut occluders) = {
                let Some(bridge) = self.paint.present.as_deref_mut() else {
                    return;
                };
                match &mut bridge.frame_captures[idx] {
                    CapturedLayer::Eligible { content, .. } => (
                        content.hit_slot,
                        content.overlay_slot,
                        std::mem::take(&mut content.overlay_occluders),
                    ),
                    CapturedLayer::Fallback { .. } => continue,
                }
            };
            occluders.clear();
            let mut overflowed = false;
            let push_rect = |occluders: &mut Vec<PresentRect>, pr: PresentRect| -> bool {
                if pr.is_empty() || occluders.last() == Some(&pr) || occluders.contains(&pr) {
                    return false;
                }
                if occluders.len() >= MAX_OVERLAY_OCCLUDERS {
                    return true;
                }
                occluders.push(pr);
                false
            };
            // Priority 1: explicit overlay/popover/`.hit()` covers, topmost-first.
            for &ov in self
                .hit
                .overlay_hits
                .get(overlay_slot..)
                .unwrap_or(&[])
                .iter()
                .rev()
            {
                if push_rect(
                    &mut occluders,
                    PresentRect::from_edges(ov[0], ov[1], ov[2], ov[3]),
                ) {
                    overflowed = true;
                    break;
                }
            }
            // Priority 2: all higher-z interactive hits, topmost-first.
            if !overflowed {
                for &(id, rect) in self.hit.hits.get(hit_slot..).unwrap_or(&[]).iter().rev() {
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
                    if push_rect(
                        &mut occluders,
                        PresentRect::from_edges(sr[0], sr[1], sr[2], sr[3]),
                    ) {
                        overflowed = true;
                        break;
                    }
                }
            }
            if let Some(CapturedLayer::Eligible { content, .. }) = self
                .paint
                .present
                .as_deref_mut()
                .and_then(|p| p.frame_captures.get_mut(idx))
            {
                content.overlay_occluders = occluders;
                content.occluders_overflowed = overflowed;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedFallbackCoreExt {
    fn finish_retained_paint_impl(&mut self);
    fn apply_retained_fallback(&mut self, cap: OpenRetainedCapture, traits: LayerTraits, reason: FallbackReason);
    fn populate_overlay_occluders(&mut self);
}

fn retain_shifted_pairs(
    vec: &mut Vec<(rune_motion::NodeId, [f32; 4])>,
    start: usize,
    f: impl Fn([f32; 4]) -> Option<[f32; 4]>,
) {
    let start = start.min(vec.len());
    let mut write = start;
    for read in start..vec.len() {
        let (id, r) = vec[read];
        if let Some(nr) = f(r) {
            vec[write] = (id, nr);
            write += 1;
        }
    }
    vec.truncate(write);
}

fn retain_shifted_help(
    vec: &mut Vec<(rune_motion::NodeId, [f32; 4], usize, Option<usize>)>,
    start: usize,
    f: impl Fn([f32; 4]) -> Option<[f32; 4]>,
) {
    let start = start.min(vec.len());
    let mut write = start;
    for read in start..vec.len() {
        let (id, r, seq, link) = vec[read];
        if let Some(nr) = f(r) {
            vec[write] = (id, nr, seq, link);
            write += 1;
        }
    }
    vec.truncate(write);
}

fn retain_shifted_drop(
    vec: &mut Vec<(rune_motion::NodeId, [f32; 4], usize)>,
    start: usize,
    f: impl Fn([f32; 4]) -> Option<[f32; 4]>,
) {
    let start = start.min(vec.len());
    let mut write = start;
    for read in start..vec.len() {
        let (id, r, seq) = vec[read];
        if let Some(nr) = f(r) {
            vec[write] = (id, nr, seq);
            write += 1;
        }
    }
    vec.truncate(write);
}

fn retain_shifted_rects(
    vec: &mut Vec<[f32; 4]>,
    start: usize,
    f: impl Fn([f32; 4]) -> Option<[f32; 4]>,
) {
    let start = start.min(vec.len());
    let mut write = start;
    for read in start..vec.len() {
        if let Some(nr) = f(vec[read]) {
            vec[write] = nr;
            write += 1;
        }
    }
    vec.truncate(write);
}

/// Shifts a `LayerScrollFadeBlurDraw` and its half-open `[start, end)` sticky `exempt_ranges`
/// across retained splices, preserving exclusive-end semantics (`z_slot < r.end`) so a retained
/// layer spliced immediately after an exempt range is never absorbed into it.
#[doc(hidden)] pub fn shift_scroll_fade_blur_for_splice(
    sfb: &mut crate::render::LayerScrollFadeBlurDraw,
    shifts: &rune_present::composite::CompositeShifts,
    instances: &mut [Instance],
) {
    sfb.layer_instance = shifts.offset_for(sfb.layer_instance);
    for r in &mut sfb.exempt_ranges {
        if r.start < r.end {
            r.start = shifts.offset_for(r.start);
            r.end = shifts.offset_for(r.end - 1).saturating_add(1);
        } else {
            r.start = shifts.offset_for(r.start);
            r.end = r.start;
        }
    }
    sfb.refresh_hash();
    if let Some(m) = instances.get_mut(sfb.layer_instance as usize) {
        m.uv = crate::render::pack_u64_f32(sfb.state_hash);
    }
}

/// Applies deterministic `z_slot` splice offsets from `bridge.base_*_offsets` so repeated
/// presenter-only re-composites never double-add shifts and videos emitted immediately before a
/// retained layer (`surface_idx < surface_slot`) stay behind it.
#[doc(hidden)] pub fn apply_composite_shifts(
    bridge: &crate::present::PresentBridge,
    surfaces: &mut [crate::render::PaintSurfaceDraw],
    shaders: &mut [crate::render::ElementShaderDraw],
    masks: &mut [crate::render::LayerMaskDraw],
) {
    #[cfg(feature = "media")]
    for (idx, (surface, &base)) in surfaces
        .iter_mut()
        .zip(&bridge.base_surface_offsets)
        .enumerate()
    {
        surface.before_instance = bridge.shifts.surface_offset_for(idx, base);
    }
    #[cfg(not(feature = "media"))]
    let _ = surfaces;
    for (shader, &base) in shaders.iter_mut().zip(&bridge.base_shader_offsets) {
        shader.layer_instance = bridge.shifts.offset_for(base);
    }
    for (mask, &base) in masks.iter_mut().zip(&bridge.base_mask_offsets) {
        mask.layer_instance = bridge.shifts.offset_for(base);
    }
}
