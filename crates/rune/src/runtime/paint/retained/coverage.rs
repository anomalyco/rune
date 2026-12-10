//! Bounded scroll-capture windows, per-leaf text/glyph/inline-image coverage proofs, virtual
//! mounted-extent intersection, and fixed-viewport-box child activation for [`crate::El::retained_layer`].

use std::ops::Range;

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
use crate::runtime::paint::content::{TextLeaf, clip::band_line_range};
use crate::runtime::rect::intersect;

impl PaintState {
    /// Returns the active device-pixel viewport window for node visibility and leaf text/image
    /// emission (`default_vp` outside retained capture). Once a scrollable capture exceeds
    /// [`POSE_MAX_RETAINED_INSTANCES`], clamps further off-screen overscan culling back to
    /// `outer_clip_px` so visible pixels finish cleanly without unbounded off-screen allocation.
    #[inline]
    pub(in crate::runtime::paint) fn retained_leaf_vp_px(
        &mut self,
        default_vp: [f32; 4],
        inst_len: usize,
    ) -> [f32; 4] {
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
    pub(in crate::runtime::paint) fn note_unpainted_retained_capture_px(
        &mut self,
        rect_px: [f32; 4],
        clip_px: [f32; 4],
    ) {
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
            self.keep.retained.mark_node_unpainted();
        }
    }
}

impl RuntimeCore {
    /// Computes the bounded content-local capture interval, device-pixel cull window, and active
    /// scroll-axis bitmask for a retained layer capture.
    ///
    /// Scrollable layers clamp off-screen overscan around `baked_offset` to at most
    /// [`POSE_MAX_CAPTURE_OVERSCAN_VP`] viewports (floored at [`POSE_MIN_CAPTURE_OVERSCAN_PT`])
    /// within `spec.scroll.populated` so huge multi-screen documents bound glyph rasterization and
    /// instance allocation up front while keeping `proven_interval` aligned to the exact capture
    /// window.
    pub(super) fn compute_bounded_capture_window(
        spec: &crate::present::RetainedLayerSpec,
        base_bounds: PresentRect,
        baked_offset: Vec2,
        scroll_axes: Option<crate::el::ScrollAxes>,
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
        let overscan_y = (vh * POSE_MAX_CAPTURE_OVERSCAN_VP).max(POSE_MIN_CAPTURE_OVERSCAN_PT);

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
            let lo = sc.populated.min_y.max(baked_offset.y - overscan_y);
            let hi = sc
                .populated
                .max_y
                .min(baked_offset.y + vh + overscan_y)
                .max(lo);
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
            (
                (oy + win_min_y.min(baked_offset.y)) * scale,
                (oy + win_max_y.max(baked_offset.y + vh)) * scale,
            )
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
    pub(in crate::runtime::paint) fn activate_retained_viewport_children(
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
            .map(|c| (c.root_node, c.spec.clone(), c.base_bounds, c.dpi_scale));
        let Some((root_node, spec, base_bounds, dpi_scale)) = open_meta else {
            return;
        };
        let baked_offset = self.baked_scroll_offset_for_capture(root_node, &spec);
        let scroll_axes = self.tree.nodes[node_index]
            .scroll
            .map(|_| self.tree.nodes[node_index].scroll_axes);
        let (proven_interval, cull_rect_px, scroll_axes_mask) =
            Self::compute_bounded_capture_window(
                &spec,
                base_bounds,
                baked_offset,
                scroll_axes,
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
        let open_child_clip = if let Some(cap) = self
            .paint
            .present
            .as_deref_mut()
            .and_then(|p| p.open_capture.as_mut())
        {
            cap.baked_scroll_offset = baked_offset;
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
        self.paint.keep.cycles.begin_retained_capture();
        if open_child_clip && let Some(inh) = self.paint.inh_scratch.get_mut(node_index) {
            inh.clip = NO_CLIP;
            inh.paint_clip = NO_CLIP;
        }
    }

    /// Verifies exact glyph-line and paragraph emission coverage for text node `leaf.i` inside an
    /// active scrollable retained capture, shrinking `proven_interval` strictly away from any
    /// omitted line bands, skipped off-window paragraphs, or unshaped waiting `Lazy` paragraphs.
    pub(in crate::runtime::paint) fn record_captured_text_coverage(&mut self, leaf: &TextLeaf) {
        let (present, keep) = (&mut self.paint.present, &mut self.paint.keep);
        let Some(cap) = present.as_deref_mut().and_then(|p| p.open_capture.as_mut()) else {
            return;
        };
        if !cap.children_active || cap.spec.scroll.is_none() || cap.early_fallback.is_some() {
            return;
        }
        let clip = leaf.clip;
        if clip[2] <= clip[0] || clip[3] <= clip[1] {
            return;
        }
        let n = &self.tree.nodes[leaf.i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        let tk = leaf.tk;
        let s = leaf.s;
        let raster = leaf.raster;
        let flow = laid.view();
        let box_x0 = leaf.r[0].min(leaf.x0).min(leaf.rest_origin[0]);
        let box_x1 = leaf.r[2]
            .max(leaf.x1)
            .max(leaf.rest_origin[0] + flow.full_width().max(1.0) * tk);

        let mut note = |rect_px: [f32; 4]| {
            let c = intersect(rect_px, clip);
            if c[2] > c[0] && c[3] > c[1] {
                cap.note_unpainted_px(c);
                keep.retained.mark_node_unpainted();
            }
        };

        let lands = self
            .motion
            .flights()
            .iter()
            .any(|f| f.lands(&n.path, n.key.as_deref()));
        if lands && !spec.display_str(n.input.as_deref()).is_empty() {
            let y0 = leaf.r[1].min(leaf.y0);
            let y1 = leaf.r[3].max(leaf.y1).max(y0 + 1.0);
            note([box_x0, y0, box_x1, y1]);
            return;
        }
        if n.run_layout.is_some() && spec.cold.advance_in.is_some() {
            return;
        }

        let fx_bleed_px = if spec.has_glyph_effects() {
            spec.effect_bleed_pt() * s
        } else {
            0.0
        };
        let em = spec
            .spans
            .iter()
            .filter_map(|sp| sp.size)
            .fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let band_pad = 2.0 * em * s + fx_bleed_px + 2.0 / raster.max(1e-4);
        let ink_pad_px = 2.0_f32.max(0.25 * em * s * tk) + fx_bleed_px;

        match laid {
            crate::text::TextLayout::Single(layout) => {
                note_omitted_layout_lines(
                    layout,
                    0..layout.len(),
                    leaf.rest_origin[1],
                    leaf.shown,
                    tk,
                    band_pad,
                    ink_pad_px,
                    [box_x0, box_x1],
                    &mut note,
                );
            }
            crate::text::TextLayout::Columns(cl) => {
                for col in &cl.columns {
                    let cx0 = leaf.rest_origin[0] + col.x * tk - ink_pad_px;
                    let cx1 = leaf.rest_origin[0]
                        + (col.x + cl.col_width.max(col.col_width)) * tk
                        + ink_pad_px;
                    if col.height >= leaf.rows.start && 0.0 <= leaf.rows.end {
                        note_omitted_layout_lines(
                            &cl.layout,
                            col.lines.clone(),
                            leaf.rest_origin[1] + col.y_offset * tk,
                            leaf.shown,
                            tk,
                            band_pad,
                            ink_pad_px,
                            [cx0, cx1],
                            &mut note,
                        );
                    } else if (col.lines.start..col.lines.end)
                        .any(|li| line_has_ink(&cl.layout, li))
                    {
                        let cy0 = leaf.rest_origin[1] - ink_pad_px;
                        let cy1 =
                            (leaf.rest_origin[1] + col.height * tk + ink_pad_px).max(cy0 + 1.0);
                        note([cx0, cy0, cx1, cy1]);
                    }
                }
            }
            crate::text::TextLayout::Paragraphs(p) => {
                let from = p
                    .paragraphs
                    .partition_point(|q| q.y + q.height < leaf.rows.start);
                let to = p.paragraphs.partition_point(|q| q.y <= leaf.rows.end);
                if let Some(last_q) = p.paragraphs[..from]
                    .iter()
                    .rev()
                    .find(|q| !q.is_shaped() || q.start < q.end)
                {
                    let first_y = p.paragraphs.first().map_or(last_q.y, |q| q.y);
                    let y0 = leaf.rest_origin[1] + first_y * tk - ink_pad_px;
                    let y1 = (leaf.rest_origin[1] + (last_q.y + last_q.height) * tk + ink_pad_px)
                        .max(y0 + 1.0);
                    note([box_x0, y0, box_x1, y1]);
                }
                if let Some(first_q) = p.paragraphs[to..]
                    .iter()
                    .find(|q| !q.is_shaped() || q.start < q.end)
                {
                    let last_q = p.paragraphs.last().unwrap_or(first_q);
                    let y0 = leaf.rest_origin[1] + first_q.y * tk - ink_pad_px;
                    let y1 = (leaf.rest_origin[1] + (last_q.y + last_q.height) * tk + ink_pad_px)
                        .max(y0 + 1.0);
                    note([box_x0, y0, box_x1, y1]);
                }
                for q in &p.paragraphs[from..to.max(from)] {
                    if !q.is_shaped() {
                        let y0 = leaf.rest_origin[1] + q.y * tk - ink_pad_px;
                        let y1 =
                            (leaf.rest_origin[1] + (q.y + q.height.max(1.0)) * tk + ink_pad_px)
                                .max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1]);
                    } else {
                        note_omitted_layout_lines(
                            &q.layout,
                            0..q.layout.len(),
                            leaf.rest_origin[1] + q.y * tk,
                            leaf.shown,
                            tk,
                            band_pad,
                            ink_pad_px,
                            [box_x0, box_x1],
                            &mut note,
                        );
                    }
                }
            }
            crate::text::TextLayout::Custom(c) => {
                if n.input.is_some() && !c.measured.is_empty() && tk > 1e-4 {
                    let top = (leaf.shown[0] - leaf.origin[1]) / tk;
                    let bottom = (leaf.shown[1] - leaf.origin[1]) / tk;
                    if top > 0.0 {
                        let y0 = leaf.origin[1] - ink_pad_px;
                        let y1 = (leaf.origin[1] + top * tk + ink_pad_px).max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1]);
                    }
                    if bottom < c.height {
                        let y0 = leaf.origin[1] + bottom * tk - ink_pad_px;
                        let y1 = (leaf.origin[1] + c.height * tk + ink_pad_px).max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1]);
                    }
                }
            }
        }
    }

    /// Computes exact [`PaintedCoverage`] for a freshly captured retained slice `drained`,
    /// combining per-leaf glyph/image coverage proofs, virtual mounted-extent bounds (excluding
    /// unmounted virtual spacer padding), and culled descendant node bounds (`!seen[j]`).
    pub(super) fn compute_painted_coverage(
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
            if inst.fade != [0; 4] {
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
            // lengths never extend proven coverage past measured mounted rows.
            if node.virtual_list()
                && let Some(v) = self.commit.virtuals.get(node.path.as_str())
                && let Some(&d) = self.paint.drawn.get(j)
                && (d[2] > 0.0 || d[3] > 0.0)
            {
                let lx = d[0] - cap.base_bounds.x + base_scroll_offset.x;
                let ly = d[1] - cap.base_bounds.y + base_scroll_offset.y;
                if v.horizontal {
                    if v.before_f64 > 0.0 {
                        let start_x = (lx - v.layout_origin.max(0.0) as f32)
                            .min(tracker.proven_interval.min_x);
                        let mounted_x =
                            lx + v.pad_left + (v.before_f64 - v.layout_origin).max(0.0) as f32;
                        tracker.note_unpainted_local([start_x, ly, mounted_x, ly + d[3].max(1.0)]);
                    }
                    if v.after_f64 > 0.0 {
                        let mounted_end_x = lx + d[2]
                            - v.pad_right
                            - (v.after_f64 - v.tail_omitted).max(0.0) as f32;
                        let end_x = (lx + d[2] + v.tail_omitted.max(0.0) as f32)
                            .max(tracker.proven_interval.max_x);
                        tracker.note_unpainted_local([
                            mounted_end_x,
                            ly,
                            end_x,
                            ly + d[3].max(1.0),
                        ]);
                    }
                } else {
                    let cur = v.mounted_row_range();
                    let rows = v.row_count();
                    let span_x0 = lx.min(0.0);
                    let span_x1 = (lx + d[2].max(1.0)).max(cap.base_bounds.w.max(1.0));
                    if cur.start > 0 && v.before_f64 > 0.0 {
                        let prev_end = v.row_end(cur.start.min(rows));
                        let start_y = (ly - v.layout_origin.max(0.0) as f32)
                            .min(tracker.proven_interval.min_y);
                        let mounted_y =
                            ly + v.pad_top + (prev_end - v.layout_origin).max(0.0) as f32;
                        tracker.note_unpainted_local([span_x0, start_y, span_x1, mounted_y]);
                    }
                    if cur.end < rows && v.after_f64 > 0.0 {
                        let missing_after = (v.after_f64 - f64::from(v.gap_pt())).max(0.0);
                        let mounted_end_y = ly + d[3]
                            - v.pad_bottom
                            - (missing_after - v.tail_omitted).max(0.0) as f32;
                        let end_y = (ly + d[3] + v.tail_omitted.max(0.0) as f32)
                            .max(tracker.proven_interval.max_y);
                        tracker.note_unpainted_local([span_x0, mounted_end_y, span_x1, end_y]);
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
                .map_or(NO_CLIP, |inh| inh.paint_clip);
            let eff_px = intersect(rect_px, parent_clip);
            if eff_px[2] > eff_px[0] && eff_px[3] > eff_px[1] {
                tracker.note_unpainted_px(eff_px);
            }
        }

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
            has_pose_blocking_descendants: cap.has_pose_blocking_descendants,
            clip_provenance,
            scroll_axes_mask: cap.scroll_axes_mask,
            fixed_viewport_box: cap.fixed_viewport_box,
        }
    }
}

#[inline]
fn line_has_ink(layout: &parley::Layout<crate::text::Ink>, li: usize) -> bool {
    let Some(line) = layout.get(li) else {
        return false;
    };
    line.items().any(|item| match item {
        parley::PositionedLayoutItem::GlyphRun(gr) => {
            !crate::text::is_hidden_size(gr.run().font_size()) && gr.glyphs().next().is_some()
        }
        parley::PositionedLayoutItem::InlineBox(_) => true,
    })
}

#[allow(clippy::too_many_arguments)]
fn note_omitted_layout_lines(
    layout: &parley::Layout<crate::text::Ink>,
    line_range: Range<usize>,
    piece_origin_y: f32,
    shown: [f32; 2],
    tk: f32,
    band_pad: f32,
    ink_pad_px: f32,
    [x0, x1]: [f32; 2],
    note: &mut impl FnMut([f32; 4]),
) {
    if line_range.is_empty() {
        return;
    }
    let band = if tk > 1e-4 {
        (shown[0] - piece_origin_y) / tk - band_pad..(shown[1] - piece_origin_y) / tk + band_pad
    } else {
        f32::NEG_INFINITY..f32::INFINITY
    };
    let (band_lo, band_hi) = band_line_range(layout, &band);
    let vis_lo = band_lo.max(line_range.start).min(line_range.end);
    let vis_hi = band_hi.min(line_range.end).max(vis_lo);

    if vis_lo > line_range.start
        && let Some(last_li) = (line_range.start..vis_lo)
            .rev()
            .find(|&li| line_has_ink(layout, li))
    {
        let first_li = (line_range.start..=last_li)
            .find(|&li| line_has_ink(layout, li))
            .unwrap_or(last_li);
        if let (Some(l0), Some(l1)) = (layout.get(first_li), layout.get(last_li)) {
            let (m0, m1) = (l0.metrics(), l1.metrics());
            let y0 = piece_origin_y + m0.block_min_coord.min(m0.content_block_min_coord) * tk
                - ink_pad_px;
            let y1 = (piece_origin_y
                + m1.block_max_coord.max(m1.content_block_max_coord) * tk
                + ink_pad_px)
                .max(y0 + 1.0);
            note([x0, y0, x1, y1]);
        }
    }

    if vis_hi < line_range.end
        && let Some(first_li) = (vis_hi..line_range.end).find(|&li| line_has_ink(layout, li))
    {
        let last_li = (first_li..line_range.end)
            .rev()
            .find(|&li| line_has_ink(layout, li))
            .unwrap_or(first_li);
        if let (Some(l0), Some(l1)) = (layout.get(first_li), layout.get(last_li)) {
            let (m0, m1) = (l0.metrics(), l1.metrics());
            let y0 = piece_origin_y + m0.block_min_coord.min(m0.content_block_min_coord) * tk
                - ink_pad_px;
            let y1 = (piece_origin_y
                + m1.block_max_coord.max(m1.content_block_max_coord) * tk
                + ink_pad_px)
                .max(y0 + 1.0);
            note([x0, y0, x1, y1]);
        }
    }
}
