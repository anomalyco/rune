//! Bounded scroll-capture windows, per-leaf text/glyph/inline-image coverage proofs, virtual
//! mounted-extent intersection, and fixed-viewport-box child activation for [`crate::El::retained_layer`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod text;

use rune_motion::Vec2;
use rune_paint::{Instance, Kind, NO_CLIP};
use rune_present::{
    POSE_AXIS_X, POSE_AXIS_Y, POSE_MAX_CAPTURE_OVERSCAN_VP, POSE_MAX_RETAINED_INSTANCES,
    POSE_MIN_CAPTURE_OVERSCAN_PT,
};

use super::super::state::PaintState;
use crate::present::{
    ClipProvenance, OpenRetainedCapture, PaintedCoverage, PopulatedRange, PresentRect,
    slice_has_layers_or_effects,
};
use crate::runtime::RuntimeCore;
use crate::runtime::rect::intersect;

/// Maximum vertical overscan (in viewports) and floor (in points) captured around a `virtual_rows`
/// viewport. Clamping virtual lists to their own mounted overscan (`<= 1.0` vp) prevents
/// `POSE_MAX_CAPTURE_OVERSCAN_VP` (`8.0`) from rasterizing multi-screen off-screen content beyond
/// the virtual window and avoids per-frame `cull_rect_px` thrash when virtual overscan `< 0.5` vp.
const POSE_VIRTUAL_MAX_CAPTURE_OVERSCAN_VP: f32 = 2.0;
const POSE_VIRTUAL_MIN_CAPTURE_OVERSCAN_PT: f32 = 64.0;

impl PaintStateRetainedCoverageExt for PaintState {
    /// Returns the active device-pixel viewport window for node visibility and leaf text/image
    /// emission (`default_vp` outside retained capture). Once a scrollable capture exceeds
    /// [`POSE_MAX_RETAINED_INSTANCES`], clamps further off-screen overscan culling back to
    /// `outer_clip_px` so visible pixels finish cleanly without unbounded off-screen allocation.
    #[inline]
    fn retained_leaf_vp_px(
        &mut self,
        default_vp: [f32; 4],
        inst_len: usize,
    ) -> [f32; 4] {
        if !super::latch::used() {
            return default_vp;
        }
        let Some(cap) = self
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.as_mut())
        else {
            return default_vp;
        };
        if !cap.children_active {
            return default_vp;
        }
        if cap.spec.scroll.is_some()
            && cap.early_fallback.is_none()
            && inst_len.saturating_sub(cap.inst_start) > POSE_MAX_RETAINED_INSTANCES
        {
            cap.budget_exceeded = true;
            return cap.outer_clip_px;
        }
        cap.cull_rect_px
    }

    /// Records an omitted/unpainted device-pixel region `rect_px` (intersected with the node's
    /// authored inner `clip_px`) against the currently open scrollable retained capture.
    #[inline]
    fn note_unpainted_retained_capture_px(
        &mut self,
        rect_px: [f32; 4],
        clip_px: [f32; 4],
    ) {
        if !super::latch::used() {
            return;
        }
        let clipped = intersect(rect_px, clip_px);
        if !(clipped[2] > clipped[0] && clipped[3] > clipped[1]) {
            return;
        }
        if let Some(cap) = self
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.as_mut())
            && cap.children_active
            && cap.early_fallback.is_none()
        {
            cap.note_unpainted_px(clipped);
            self.keep.or_insert().retained.mark_node_unpainted();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateRetainedCoverageExt {
    fn retained_leaf_vp_px(&mut self, default_vp: [f32; 4], inst_len: usize) -> [f32; 4];
    fn note_unpainted_retained_capture_px(&mut self, rect_px: [f32; 4], clip_px: [f32; 4]);
}

impl PaintRetainedCoverageCoreExt for RuntimeCore {
    /// Computes the bounded content-local capture interval, device-pixel cull window, and active
    /// scroll-axis bitmask for a retained layer capture.
    ///
    /// Scrollable layers clamp off-screen overscan around `baked_offset` to at most
    /// [`POSE_MAX_CAPTURE_OVERSCAN_VP`] viewports (floored at [`POSE_MIN_CAPTURE_OVERSCAN_PT`])
    /// within `spec.scroll.populated` so huge multi-screen documents bound glyph rasterization and
    /// instance allocation up front while keeping `proven_interval` aligned to the exact capture
    /// window.
    /// Returns `Some((overscan_vp, mounted_min_y, mounted_max_y))` when `node_index` owns a
    /// vertical `virtual_rows` list so capture overscan stays bounded to the mounted virtual
    /// window (`0.5..=1.0` vp) instead of `POSE_MAX_CAPTURE_OVERSCAN_VP` (`8.0` vp).
    fn virtual_capture_window_y(
        &self,
        node_index: usize,
    ) -> Option<(f32, Option<f32>, Option<f32>)> {
        let Ok(Some((_, v))) = self.structural_virtual_list_for_viewport(node_index) else {
            return None;
        };
        let overscan_vp = v.overscan_vp().clamp(0.0, POSE_VIRTUAL_MAX_CAPTURE_OVERSCAN_VP);
        let cur = v.mounted_row_range();
        let logical_rows = v.logical_row_count();
        let pad = v.pad_start_f64();
        let top = v.top;
        let mounted_lo = (cur.start > 0).then(|| (top + pad + v.row_end(cur.start)) as f32);
        let mounted_hi = (cur.end < logical_rows).then(|| (top + pad + v.prefix(cur.end)) as f32);
        Some((overscan_vp, mounted_lo, mounted_hi))
    }

    fn compute_bounded_capture_window(
        spec: &crate::present::RetainedLayerSpec,
        base_bounds: PresentRect,
        baked_offset: Vec2,
        scroll_axes: Option<crate::el::ScrollAxes>,
        virtual_window_y: Option<(f32, Option<f32>, Option<f32>)>,
        scale: f32,
    ) -> (PopulatedRange, [f32; 4], u8) {
        let Some(sc) = spec.scroll else {
            return (PopulatedRange::default(), NO_CLIP, 0);
        };
        let pop_scrolls_x = sc.populated.max_x > sc.populated.min_x;
        let pop_scrolls_y = sc.populated.max_y > sc.populated.min_y;
        let (scrolls_x, scrolls_y) = if pop_scrolls_x || pop_scrolls_y {
            (pop_scrolls_x, pop_scrolls_y)
        } else {
            let sx = scroll_axes.is_some_and(crate::el::ScrollAxes::x);
            let sy = scroll_axes.is_some_and(crate::el::ScrollAxes::y) || !sx;
            (sx, sy)
        };
        let axes_mask =
            (if scrolls_x { POSE_AXIS_X } else { 0 }) | (if scrolls_y { POSE_AXIS_Y } else { 0 });

        let vw = base_bounds.w.max(0.0);
        let vh = base_bounds.h.max(0.0);
        let overscan_x = (vw * POSE_MAX_CAPTURE_OVERSCAN_VP).max(POSE_MIN_CAPTURE_OVERSCAN_PT);
        let overscan_y = match virtual_window_y {
            Some((v_vp, _, _)) => (vh * v_vp).max(POSE_VIRTUAL_MIN_CAPTURE_OVERSCAN_PT),
            None => (vh * POSE_MAX_CAPTURE_OVERSCAN_VP).max(POSE_MIN_CAPTURE_OVERSCAN_PT),
        };

        let (win_min_x, win_max_x) = if pop_scrolls_x {
            let lo = sc.populated.min_x.max(baked_offset.x - overscan_x);
            let hi = sc
                .populated
                .max_x
                .min(baked_offset.x + vw + overscan_x)
                .max(lo);
            (lo, hi)
        } else {
            (sc.populated.min_x, sc.populated.max_x)
        };
        let (win_min_y, win_max_y) = if pop_scrolls_y {
            let mut lo = sc.populated.min_y.max(baked_offset.y - overscan_y);
            let mut hi = sc
                .populated
                .max_y
                .min(baked_offset.y + vh + overscan_y)
                .max(lo);
            if let Some((_, mounted_lo, mounted_hi)) = virtual_window_y {
                if let Some(mlo) = mounted_lo
                    && mlo.is_finite()
                {
                    lo = lo.max(mlo.min(baked_offset.y));
                }
                if let Some(mhi) = mounted_hi
                    && mhi.is_finite()
                {
                    hi = hi.min(mhi.max(baked_offset.y + vh)).max(lo);
                }
            }
            (lo, hi)
        } else {
            (sc.populated.min_y, sc.populated.max_y)
        };

        let proven = PopulatedRange::new(win_min_x, win_max_x, win_min_y, win_max_y);
        let ox = base_bounds.x - baked_offset.x;
        let oy = base_bounds.y - baked_offset.y;
        let non_scroll_pad = 64.0 * scale;

        let (cull_x0, cull_x1) = if pop_scrolls_x {
            (
                (ox + win_min_x.min(baked_offset.x)) * scale,
                (ox + win_max_x.max(baked_offset.x + vw)) * scale,
            )
        } else {
            (
                (ox + win_min_x) * scale - non_scroll_pad,
                (ox + win_min_x + vw) * scale + non_scroll_pad,
            )
        };
        let (cull_y0, cull_y1) = if pop_scrolls_y {
            if virtual_window_y.is_some() {
                // Keep virtual-list screen-space cull bounds anchored to the viewport + bounded
                // overscan rather than mounted content edges (`mounted_lo`/`mounted_hi`), which
                // shift in screen pixels on every scroll frame and thrash `cull_same == false`.
                // `proven_interval` above remains strictly clamped to mounted rows.
                (
                    (base_bounds.y - overscan_y) * scale,
                    (base_bounds.y + vh + overscan_y) * scale,
                )
            } else {
                (
                    (oy + win_min_y.min(baked_offset.y)) * scale,
                    (oy + win_max_y.max(baked_offset.y + vh)) * scale,
                )
            }
        } else {
            (
                (oy + win_min_y) * scale - non_scroll_pad,
                (oy + win_min_y + vh) * scale + non_scroll_pad,
            )
        };

        (proven, [cull_x0, cull_y0, cull_x1, cull_y1], axes_mask)
    }

    /// Activates child capture right after a fixed scroll viewport finishes painting its own
    /// stationary box (background, border, shadows) and registering its own stationary root
    /// wheel/hit targets into the non-posed prefix.
    #[inline]
    fn activate_retained_viewport_children(
        &mut self,
        node_index: usize,
        layers_len: usize,
    ) {
        if !super::latch::used() {
            return;
        }
        if !self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .is_some_and(|c| c.node_index == node_index && !c.children_active)
        {
            return;
        }
        self.activate_retained_viewport_children_cold(node_index, layers_len);
    }

    #[cold]
    #[inline(never)]
    fn activate_retained_viewport_children_cold(
        &mut self,
        node_index: usize,
        layers_len: usize,
    ) {
        let open_meta = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .filter(|c| c.node_index == node_index && !c.children_active)
            .map(|c| (c.root_node, c.spec.clone(), c.base_bounds, c.outer_clip_px, c.dpi_scale));
        let Some((root_node, spec, base_bounds, outer_clip_px, dpi_scale)) = open_meta else {
            return;
        };
        let baked_offset = self.baked_scroll_offset_for_capture(root_node, &spec);
        let scroll_axes = self.tree.nodes[node_index]
            .scroll
            .map(|_| self.tree.nodes[node_index].scroll_axes);
        let virtual_window_y = self.virtual_capture_window_y(node_index);
        let (proven_interval, cull_rect_px, scroll_axes_mask) =
            Self::compute_bounded_capture_window(
                &spec,
                base_bounds,
                baked_offset,
                scroll_axes,
                virtual_window_y,
                dpi_scale,
            );
        let inst_len = self.instances.len();
        let surf_len = self.surfaces.len();
        let hit_len = self.hit.hits.len();
        let wheel_len = self.hit.wheel_hits.len();
        let help_len = self.hit.help_hits.len();
        let drop_len = self.hit.drop_hits.len();
        let overlay_len = self.hit.overlay_hits.len();
        let shader_len = self.paint.element_shaders.len();
        let mask_len = self.paint.layer_masks.len();
        let mat_len = self.paint.materials.len();
        let scroll_fade_cap = self
            .should_skip_retained_root_scroll_fade(node_index)
            .then(|| {
                self.compute_root_scroll_fade_capture(
                    node_index,
                    dpi_scale,
                    outer_clip_px,
                    base_bounds,
                )
            });
        let open_child_clip = if let Some(cap) = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.as_mut())
        {
            cap.baked_scroll_offset = baked_offset;
            cap.scroll_fade = scroll_fade_cap;
            cap.proven_interval = proven_interval;
            cap.cull_rect_px = cull_rect_px;
            cap.scroll_axes_mask = scroll_axes_mask;
            cap.layer_depth = layers_len;
            cap.inst_start = inst_len;
            cap.surface_start = surf_len;
            cap.hit_start = hit_len;
            cap.wheel_start = wheel_len;
            cap.help_start = help_len;
            cap.drop_start = drop_len;
            cap.overlay_start = overlay_len;
            cap.shader_start = shader_len;
            cap.mask_start = mask_len;
            cap.material_start = mat_len;
            cap.children_active = true;
            cap.cycles_active = true;
            cap.early_fallback.is_none()
        } else {
            return;
        };
        if open_child_clip {
            self.paint.keep.or_insert().retained.begin_open_capture();
        }
        self.paint.keep.or_insert().cycles.begin_retained_capture();
        if open_child_clip && let Some(mut inh) = self.paint.inh_scratch.get(node_index).copied() {
            self.paint.set_inh_clips(
                &mut inh,
                crate::runtime::paint::inh::CLIP_DEFAULT,
                NO_CLIP,
                NO_CLIP,
            );
            let prev_cold = *self.paint.inh_cold_of(&inh);
            let clear_fade = scroll_fade_cap.is_some()
                && (prev_cold.fade != [0.0; 4] || prev_cold.paint_fade != [0.0; 4]);
            if prev_cold.rounded.is_some() || clear_fade {
                let mut cold = prev_cold;
                cold.rounded = None;
                if clear_fade {
                    cold.fade = [0.0; 4];
                    cold.fade_origin = NO_CLIP;
                    cold.paint_fade = [0.0; 4];
                    cold.paint_fade_origin = NO_CLIP;
                }
                inh.cold = self.paint.store_inh_cold(inh.cold, cold);
            }
            self.paint.inh_scratch[node_index] = inh;
        }
    }

    /// Computes exact [`PaintedCoverage`] for a freshly captured retained slice `drained`,
    /// combining per-leaf glyph/image coverage proofs, virtual mounted-extent bounds (excluding
    /// unmounted virtual spacer padding), and culled descendant node bounds (`!seen[j]`).
    fn compute_painted_coverage(
        &self,
        cap: &OpenRetainedCapture,
        base_scroll_offset: Vec2,
        drained: &[Instance],
    ) -> PaintedCoverage {
        let s = cap.dpi_scale;
        let has_inner_layers_or_effects = slice_has_layers_or_effects(drained);
        let mut clip_provenance = ClipProvenance::ProvenFixedRect;

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for inst in drained {
            if matches!(inst.kind(), Some(Kind::LayerEnd)) {
                continue;
            }
            if !cap.children_active && inst.fade != [0; 4] {
                clip_provenance = ClipProvenance::AmbiguousOuterClip;
            }
            let x0 = inst.rect[0] / s - cap.base_bounds.x + base_scroll_offset.x;
            let y0 = inst.rect[1] / s - cap.base_bounds.y + base_scroll_offset.y;
            let x1 = (inst.rect[0] + inst.rect[2]) / s - cap.base_bounds.x + base_scroll_offset.x;
            let y1 = (inst.rect[1] + inst.rect[3]) / s - cap.base_bounds.y + base_scroll_offset.y;
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                min_x = min_x.min(x0);
                min_y = min_y.min(y0);
                max_x = max_x.max(x1);
                max_y = max_y.max(y1);
            }
        }

        let painted_bounds = if min_x <= max_x && min_y <= max_y {
            PresentRect::from_edges(min_x, min_y, max_x, max_y)
        } else {
            PresentRect::ZERO
        };

        let mut tracker = cap.clone();
        tracker.baked_scroll_offset = base_scroll_offset;
        if cap.spec.scroll.is_none() {
            tracker.proven_interval = PopulatedRange::new(
                painted_bounds.x,
                painted_bounds.right(),
                painted_bounds.y,
                painted_bounds.bottom(),
            );
        }

        let n_nodes = self.tree.nodes.len();
        for j in cap.node_index..n_nodes {
            if j > cap.node_index && !self.is_descendant_of(j, cap.node_index) {
                break;
            }
            let node = &self.tree.nodes[j];
            if node.hidden() {
                continue;
            }
            // Strip unmounted virtual leading/trailing spacer padding so estimated document
            // lengths never extend proven coverage past measured mounted rows. For a nested
            // `.virtual_rows` enclosed by an inner scrollport, intersect its unmounted spacers
            // with the enclosing inner scrollport clip so spacers strictly outside the inner
            // viewport never truncate outer `PoseOnly` coverage.
            if node.virtual_list()
                && let Some(v) = self.commit.virtuals.get(node.path.as_str())
                && let Some(&d) = self.paint.drawn.get(j)
                && (d[2] > 0.0 || d[3] > 0.0)
            {
                let nested_clip_local = (j > cap.node_index)
                    .then(|| self.inner_scroll_ancestor(cap.node_index, j))
                    .flatten()
                    .map(|_| {
                        let mut clip_local = node
                            .parent()
                            .and_then(|p| self.paint.inh_scratch.get(p))
                            .map_or(NO_CLIP, |inh| self.paint.inh_paint_clip_of(inh));
                        if clip_local != NO_CLIP {
                            clip_local = [
                                clip_local[0] / s - cap.base_bounds.x + base_scroll_offset.x,
                                clip_local[1] / s - cap.base_bounds.y + base_scroll_offset.y,
                                clip_local[2] / s - cap.base_bounds.x + base_scroll_offset.x,
                                clip_local[3] / s - cap.base_bounds.y + base_scroll_offset.y,
                            ];
                        }
                        let mut cur = node.parent();
                        while let Some(p) = cur {
                            if p == cap.node_index {
                                break;
                            }
                            if self.tree.nodes[p].scroll.is_some()
                                && let Some(&sd) = self.paint.drawn.get(p)
                            {
                                let s_local = [
                                    sd[0] - cap.base_bounds.x + base_scroll_offset.x,
                                    sd[1] - cap.base_bounds.y + base_scroll_offset.y,
                                    sd[0] + sd[2] - cap.base_bounds.x + base_scroll_offset.x,
                                    sd[1] + sd[3] - cap.base_bounds.y + base_scroll_offset.y,
                                ];
                                clip_local = intersect(clip_local, s_local);
                            }
                            cur = self.tree.nodes[p].parent();
                        }
                        clip_local
                    });
                let note_spacer = |tracker: &mut OpenRetainedCapture, local: [f32; 4]| {
                    let eff = match nested_clip_local {
                        Some(clip_local) => intersect(local, clip_local),
                        None => local,
                    };
                    if eff[2] > eff[0] && eff[3] > eff[1] {
                        tracker.note_unpainted_local(eff);
                    }
                };
                let lx = d[0] - cap.base_bounds.x + base_scroll_offset.x;
                let ly = d[1] - cap.base_bounds.y + base_scroll_offset.y;
                if v.horizontal {
                    if v.before_f64 > 0.0 {
                        let start_x = (lx - v.layout_origin.max(0.0) as f32)
                            .min(tracker.proven_interval.min_x);
                        let mounted_x =
                            lx + v.pad_left + (v.before_f64 - v.layout_origin).max(0.0) as f32;
                        note_spacer(&mut tracker, [start_x, ly, mounted_x, ly + d[3].max(1.0)]);
                    }
                    if v.after_f64 > 0.0 {
                        let mounted_end_x = lx + d[2]
                            - v.pad_right
                            - (v.after_f64 - v.tail_omitted).max(0.0) as f32;
                        let end_x = (lx + d[2] + v.tail_omitted.max(0.0) as f32)
                            .max(tracker.proven_interval.max_x);
                        note_spacer(
                            &mut tracker,
                            [mounted_end_x, ly, end_x, ly + d[3].max(1.0)],
                        );
                    }
                } else {
                    let cur = v.mounted_row_range();
                    let rows = v.row_count();
                    let span_x0 = lx.min(0.0);
                    let span_x1 = (lx + d[2].max(1.0)).max(cap.base_bounds.w.max(1.0));
                    let growth_origin = self.virtual_growth_origin(j);
                    let base_ly = f64::from(ly) - growth_origin;
                    if cur.start > 0 && v.before_f64 > 0.0 {
                        let prev_end = v.row_end(cur.start.min(rows));
                        let start_y = ((base_ly - v.layout_origin.max(0.0)) as f32)
                            .min(tracker.proven_interval.min_y);
                        let mounted_y = (base_ly
                            + f64::from(v.pad_top)
                            + (prev_end - v.layout_origin).max(0.0)) as f32;
                        note_spacer(&mut tracker, [span_x0, start_y, span_x1, mounted_y]);
                    }
                    if cur.end < v.logical_row_count() && v.after_f64 > 0.0 {
                        let mounted_end_y = (base_ly
                            + f64::from(v.pad_top)
                            + (v.prefix(cur.end.min(rows)) - v.layout_origin).max(0.0)) as f32;
                        let end_y = ((base_ly + (v.extent() - v.layout_origin).max(0.0)) as f32)
                            .max(tracker.proven_interval.max_y);
                        note_spacer(&mut tracker, [span_x0, mounted_end_y, span_x1, end_y]);
                    }
                }
            }

            if j == cap.node_index || self.paint.seen.get(j).copied().unwrap_or(false) {
                continue;
            }
            let Some(&d) = self.paint.drawn.get(j) else {
                continue;
            };
            if d[2] <= 0.0 || d[3] <= 0.0 {
                continue;
            }
            let rect_px = [d[0] * s, d[1] * s, (d[0] + d[2]) * s, (d[1] + d[3]) * s];
            let parent_clip = node
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(NO_CLIP, |inh| self.paint.inh_paint_clip_of(inh));
            let eff_px = intersect(rect_px, parent_clip);
            if eff_px[2] > eff_px[0] && eff_px[3] > eff_px[1] {
                tracker.note_unpainted_px(eff_px);
            }
        }

        let mut pose_blocked = cap.has_pose_blocking_descendants;
        let threshold_bounds = if self
            .tree
            .nodes
            .get(cap.node_index)
            .is_some_and(|n| n.scroll.is_some())
        {
            match self
                .scroll
                .scrolls
                .get(&cap.root_node)
                .ok_or(())
                .and_then(|st| {
                    let b = self.compute_viewport_threshold_bounds(cap.node_index, st)?;
                    Ok((st.max, b))
                }) {
                Ok((max_y, (lo, lo_inc, hi, hi_inc))) => crate::present::ScrollThresholdBounds {
                    scroll_max_y_pt: max_y,
                    min_pt: lo,
                    max_pt: hi,
                    min_inclusive: lo_inc,
                    max_inclusive: hi_inc,
                },
                Err(()) => {
                    pose_blocked = true;
                    crate::present::ScrollThresholdBounds::UNCONSTRAINED
                }
            }
        } else {
            crate::present::ScrollThresholdBounds::UNCONSTRAINED
        };

        PaintedCoverage {
            painted_interval: PopulatedRange::new(
                tracker.proven_interval.min_x,
                tracker.proven_interval.max_x,
                tracker.proven_interval.min_y,
                tracker.proven_interval.max_y,
            ),
            painted_bounds,
            culled_any: tracker.culled_any,
            enclosing_layer_depth: cap.layer_depth,
            has_inner_layers_or_effects,
            has_pose_blocking_descendants: pose_blocked,
            clip_provenance,
            scroll_axes_mask: cap.scroll_axes_mask,
            fixed_viewport_box: cap.fixed_viewport_box,
            threshold_bounds,
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedCoverageCoreExt {
    fn virtual_capture_window_y(&self, node_index: usize) -> Option<(f32, Option<f32>, Option<f32>)>;
    fn compute_bounded_capture_window(spec: &crate::present::RetainedLayerSpec, base_bounds: PresentRect, baked_offset: Vec2, scroll_axes: Option<crate::el::ScrollAxes>, virtual_window_y: Option<(f32, Option<f32>, Option<f32>)>, scale: f32) -> (PopulatedRange, [f32; 4], u8);
    fn activate_retained_viewport_children(&mut self, node_index: usize, layers_len: usize);
    fn activate_retained_viewport_children_cold(&mut self, node_index: usize, layers_len: usize);
    fn compute_painted_coverage(&self, cap: &OpenRetainedCapture, base_scroll_offset: Vec2, drained: &[Instance]) -> PaintedCoverage;
}
