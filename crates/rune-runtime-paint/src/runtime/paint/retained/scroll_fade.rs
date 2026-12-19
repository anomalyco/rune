//! Paint-time admission, prefix flat-opaque backdrop certification, `below_sticky` child-0 inset
//! calculation, and single-pass fallback retry for root 1D vertical `.scroll_fade(...)` on
//! `El::retained_layer` (`PoseOnly` fast path).

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

mod overlap;

use rune_motion::snap::grid;
use rune_paint::{Instance, Kind, layer_blur_sigma, shader_consts::CONTINUOUS_K};

use crate::el::{ScrollAxes, StickyEdge};
use crate::present::{
    CapturedLayer, FallbackReason, LayerTraits, OpenRetainedCapture, PaintedCoverage,
    PresentBridge, PresentRect, RetainedScrollFadeEdge, RetainedScrollFadeSpec, ScrollFadeCapture,
};
use crate::runtime::RuntimeCore;
use crate::runtime::paint::state::pixel_snap;
use crate::runtime::scroll::sticky::{StickyTopPhase, shift};
use crate::runtime::types::Node;

/// Returns `true` when `node` is a 1D vertical scroll viewport with an active, finite, blur-free,
/// stop-free `.scroll_fade(...)` and no explicit `.clip(...)` mask — eligible for scrim-based
/// `PoseOnly` certification once its prefix backdrop is proven flat and opaque.
#[inline]
#[doc(hidden)]
pub fn is_certifiable_root_scroll_fade(node: &Node) -> bool {
    let edges = node.scroll_edges;
    node.scroll.is_some()
        && node.scroll_axes == ScrollAxes::Y
        && edges.fade.is_finite()
        && edges.fade > 0.0
        && node.vis.clip.is_none()
        && !edges.fade_style.has_blur()
        && edges.fade_style.stops.is_none()
        && edges
            .fade_style
            .end
            .is_none_or(|e| e.stops.is_none() && e.width.is_finite() && e.width >= 0.0)
}

#[inline]
pub(super) fn all_finite(a: [f32; 4]) -> bool {
    a.iter().all(|v| v.is_finite())
}

#[inline]
pub(super) fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > b[0] && a[0] < b[2] && a[3] > b[1] && a[1] < b[3]
}

/// Returns `true` if `inst` (at `layer_depth == 0`) can write non-zero coverage into any pixel
/// center of the integer-aligned device-pixel rectangle `band`.
///
/// For unfeathered `Kind::Rect` / `Gradient` / `Dashed` / `Inset` / `Image`, uses exact rect/clip
/// extents (plus `(soft - 0.5).max(0.0)` for feathered edges) instead of `quad_bounds()`'s `+1 px`
/// vertex apron so adjacent sidebars and toolbars touching `band`'s edge do not falsely reject.
/// Fails closed (`true`) on non-finite geometry or missing `quad_bounds`.
fn instance_overlaps_int_band(inst: &Instance, kind: Kind, band: [f32; 4]) -> bool {
    if !all_finite(inst.clip) {
        return true;
    }
    if inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
        return false;
    }
    let bounds = match kind {
        Kind::Rect | Kind::Gradient | Kind::Dashed | Kind::Inset => {
            if !all_finite(inst.rect) || !inst.params[2].is_finite() || inst.params[2] < 0.0 {
                return true;
            }
            let pad = (inst.params[2] - 0.5).max(0.0);
            [
                inst.rect[0] - pad,
                inst.rect[1] - pad,
                inst.rect[0] + inst.rect[2] + pad,
                inst.rect[1] + inst.rect[3] + pad,
            ]
        }
        Kind::Image => {
            if !all_finite(inst.rect) {
                return true;
            }
            [
                inst.rect[0],
                inst.rect[1],
                inst.rect[0] + inst.rect[2],
                inst.rect[1] + inst.rect[3],
            ]
        }
        Kind::Effect | Kind::BackdropBlur => match inst.damage_quad_bounds() {
            Some((x0, y0, x1, y1)) => [x0, y0, x1, y1],
            None => return true,
        },
        Kind::Shadow
        | Kind::Glyph
        | Kind::Segment
        | Kind::Triangle
        | Kind::Layer
        | Kind::LayerEnd
        | Kind::Radial => match inst.quad_bounds() {
            Some(qb) => qb,
            None => return true,
        },
    };
    if !all_finite(bounds) {
        return true;
    }
    let vis = [
        bounds[0].max(inst.clip[0]),
        bounds[1].max(inst.clip[1]),
        bounds[2].min(inst.clip[2]),
        bounds[3].min(inst.clip[3]),
    ];
    rects_overlap(vis, band)
}

/// Returns `true` when `inst` is a borderless, unfeathered, non-slanted, unfaded, opaque flat
/// `Kind::Rect` covering `band` completely clear of `CONTINUOUS_K * |radii| + 1.0` corner cutouts.
fn is_flat_opaque_covering_rect(inst: &Instance, band: [f32; 4]) -> bool {
    if inst.kind() != Some(Kind::Rect)
        || !all_finite(inst.rect)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
        || !all_finite(inst.border)
        || !all_finite(inst.params)
        || !all_finite(inst.uv)
        || !all_finite(inst.clip)
    {
        return false;
    }
    if !(inst.fill[3] >= 1.0 - 1e-6 && inst.fill[3] <= 1.0 + 1e-6)
        || inst.params[0] != 0.0
        || inst.params[2] != 0.0
        || inst.uv != [0.0; 4]
        || inst.fade != [0; 4]
    {
        return false;
    }
    let [rx0, ry0, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0) {
        return false;
    }
    let (rx1, ry1) = (rx0 + rw, ry0 + rh);
    let [bx0, by0, bx1, by1] = band;
    if rx0 > bx0 || ry0 > by0 || rx1 < bx1 || ry1 < by1 {
        return false;
    }
    if inst.clip[0] > bx0 || inst.clip[1] > by0 || inst.clip[2] < bx1 || inst.clip[3] < by1 {
        return false;
    }
    let cut = |r: f32| if r == 0.0 { 0.0 } else { CONTINUOUS_K * r.abs() + 1.0 };
    let [tl, tr, br, bl] = inst.radii.map(cut);
    !(tl > 0.0 && bx0 < rx0 + tl && by0 < ry0 + tl)
        && !(tr > 0.0 && bx1 > rx1 - tr && by0 < ry0 + tr)
        && !(br > 0.0 && bx1 > rx1 - br && by1 > ry1 - br)
        && !(bl > 0.0 && bx0 < rx0 + bl && by1 > ry1 - bl)
}

const MAX_PREFIX_LAYER_DEPTH: usize = 32;
pub(super) const OVERLAP_EPS_PX: f32 = 1e-3;

#[inline]
pub(super) fn union_rect(dst: &mut Option<[f32; 4]>, r: [f32; 4]) {
    if r[2] > r[0] && r[3] > r[1] {
        *dst = Some(match *dst {
            Some(e) => [e[0].min(r[0]), e[1].min(r[1]), e[2].max(r[2]), e[3].max(r[3])],
            None => r,
        });
    }
}

/// Reverse-scans `prefix` (`self.instances[..inst_start]`) across the integer-aligned device-pixel
/// fade band `band`, returning the verbatim `Instance::fill` of the topmost overlapping instance
/// iff it is a flat opaque `Kind::Rect` at `layer_depth == 0` covering `band` clear of borders,
/// gradients, slants, fades, and `CONTINUOUS_K * |radii| + 1.0` corner cutouts, with no
/// translucent/image/shadow/text/layer instance (including any child or blur/filter expansion
/// inside a `Kind::Layer` scope) overlapping `band` above it.
#[doc(hidden)]
pub fn certify_prefix_backdrop_fill(prefix: &[Instance], band: [f32; 4]) -> Option<[f32; 4]> {
    certify_prefix_backdrop_fill_at(prefix, band).map(|(fill, _)| fill)
}

fn certify_prefix_backdrop_fill_at(prefix: &[Instance], band: [f32; 4]) -> Option<([f32; 4], usize)> {
    if !all_finite(band) || band[2] <= band[0] || band[3] <= band[1] {
        return None;
    }
    let mut stack: [Option<[f32; 4]>; MAX_PREFIX_LAYER_DEPTH] = [None; MAX_PREFIX_LAYER_DEPTH];
    let mut depth = 0usize;
    for (idx, inst) in prefix.iter().enumerate().rev() {
        let kind = inst.kind()?;
        match kind {
            Kind::LayerEnd => {
                if depth >= MAX_PREFIX_LAYER_DEPTH {
                    return None;
                }
                stack[depth] = None;
                depth += 1;
                continue;
            }
            Kind::Layer => {
                depth = depth.checked_sub(1)?;
                let mut edges = stack[depth];
                if !all_finite(inst.rect)
                    || !all_finite(inst.clip)
                    || !all_finite(inst.params)
                    || !all_finite(inst.fill)
                    || !all_finite(inst.border)
                    || inst.rect[2] < 0.0
                    || inst.rect[3] < 0.0
                    || !(0.0..=65535.0).contains(&inst.params[0])
                    || inst.params[0].fract() != 0.0
                {
                    return None;
                }
                if inst.fill[3] <= 0.0 || inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
                    continue;
                }
                // Reject side-table/special layer modes (`cache`, `shader`, `affine`, `mask`,
                // `perspective`, `motion_blur`, `scroll_fade_blur`, `drop_shadow`, `fade_stops`)
                // and rotated layers: they can remap child coordinates or expand past `inst.clip`.
                if inst.params[3] != 0.0 || inst.border[1] != 0.0 {
                    return None;
                }
                union_rect(
                    &mut edges,
                    [inst.rect[0], inst.rect[1], inst.rect[0] + inst.rect[2], inst.rect[1] + inst.rect[3]],
                );
                let Some(e) = edges else { continue };
                let filter_pad = if !inst.layer_filter().is_linear() || inst.layer_mips() { 1.0 } else { 0.0 };
                let grow = (3.0 * layer_blur_sigma(inst.params[2])).ceil() + filter_pad;
                let c = inst.clip;
                let raw = [
                    (e[0] - grow).max(c[0] - grow),
                    (e[1] - grow).max(c[1] - grow),
                    (e[2] + grow).min(c[2] + grow),
                    (e[3] + grow).min(c[3] + grow),
                ];
                if raw[2] > raw[0] && raw[3] > raw[1] {
                    let vis = [raw[0].floor(), raw[1].floor(), raw[2].ceil(), raw[3].ceil()];
                    if !all_finite(vis) {
                        return None;
                    }
                    if depth == 0 {
                        if rects_overlap(vis, band) {
                            return None;
                        }
                    } else {
                        union_rect(&mut stack[depth - 1], vis);
                    }
                }
                continue;
            }
            _ if depth > 0 => {
                if !all_finite(inst.rect) || !all_finite(inst.clip) || !all_finite(inst.params) {
                    return None;
                }
                if inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
                    continue;
                }
                if kind == Kind::Rect
                    && inst.fill[3].is_finite()
                    && inst.border[3].is_finite()
                    && inst.fill[3] <= 0.0
                    && inst.border[3] <= 0.0
                {
                    continue;
                }
                if matches!(kind, Kind::Segment | Kind::Triangle | Kind::Shadow | Kind::Glyph)
                    && (!all_finite(inst.uv) || !all_finite(inst.border))
                {
                    return None;
                }
                let (x0, y0, x1, y1) = inst.layer_bounds_non_scope();
                if !all_finite([x0, y0, x1, y1]) {
                    return None;
                }
                union_rect(&mut stack[depth - 1], [x0, y0, x1, y1]);
                continue;
            }
            _ => {}
        }
        if kind == Kind::Rect && inst.fill[3] <= 0.0 && inst.border[3] <= 0.0 {
            continue;
        }
        if !instance_overlaps_int_band(inst, kind, band) {
            continue;
        }
        return is_flat_opaque_covering_rect(inst, band).then_some((inst.fill, idx));
    }
    None
}

impl PaintRetainedScrollFadeCoreExt for RuntimeCore {
    #[inline]
    fn should_skip_retained_root_scroll_fade(&self, i: usize) -> bool {
        if !PresentBridge::ENABLED {
            return false;
        }
        let Some(node) = self.tree.nodes.get(i) else {
            return false;
        };
        if !is_certifiable_root_scroll_fade(node) {
            return false;
        }
        self.paint.present.as_deref().is_some_and(|b| {
            b.open_capture.as_ref().is_some_and(|c| {
                c.node_index == i
                    && c.early_fallback.is_none()
                    && c.fixed_viewport_box
                    && c.spec.scroll.is_some()
                    && !b.fallback_fresh_ids.iter().any(|&(id, _)| id == c.spec.id)
            })
        })
    }

    fn compute_root_scroll_fade_capture(
        &self,
        viewport_idx: usize,
        s: f32,
        outer_clip_px: [f32; 4],
        base_bounds: PresentRect,
    ) -> ScrollFadeCapture {
        let plain = ScrollFadeCapture {
            valid: true,
            has_below_sticky_header: false,
            top_inset_px: 0.0,
            top_hidden_origin_y: 0.0,
        };
        let edges = self.tree.nodes[viewport_idx].scroll_edges;
        if !edges.fade_style.below_sticky || !self.tree.has_sticky {
            return plain;
        }
        let h = viewport_idx + 1;
        if self.tree.nodes.get(h).is_none_or(|c| c.parent() != Some(viewport_idx)) {
            return plain;
        }
        let Some((StickyEdge::Top, inset, false)) = self.sticky_y_of(h) else {
            return plain;
        };
        if self.tree.nodes[h].hidden() {
            return ScrollFadeCapture::INVALID;
        }
        let (frame, Some(vp)) = self.sticky_frame_of(h, StickyEdge::Top) else {
            return plain;
        };
        if vp != viewport_idx {
            return plain;
        }
        let n = &self.tree.nodes[h];
        let Some(p) = self.scene.presented(n.id) else {
            return plain;
        };
        let own = self
            .scene
            .get(n.id, rune_motion::prop::OFFSET)
            .unwrap_or(rune_motion::Vec2::ZERO);
        let Some(&inh) = self.paint.inh_scratch.get(viewport_idx) else {
            return plain;
        };
        let top = p.rect.y - own.y + inh.dy + self.paint.row_dy_at(h);
        let left = p.rect.x - own.x + inh.dx;
        let row_h = self.paint.row_h_at(h);
        let height = if row_h >= 0.0 { row_h } else { p.rect.h };
        let raw_shift = shift(StickyEdge::Top, inset, [top, top + height, left, left + p.rect.w], frame);
        let st = self.scroll.scrolls.get(&self.tree.nodes[viewport_idx].id);
        let drawn_y = st.and_then(|st| {
            (!matches!(st.drawn, crate::runtime::PixelHold::Unseen)).then(|| st.drawn.y())
        });
        let phase = st
            .and_then(|st| self.sticky_top_phase_for_node(viewport_idx, h, st.offset, drawn_y).ok());
        let (eff_shift, y_stick) = if raw_shift <= 0.0 {
            match phase {
                Some(StickyTopPhase::Unstuck { .. }) => return plain,
                Some(StickyTopPhase::Clamped { y_stick, .. }) => {
                    // Flush-top header captured at `scroll_y == 0`: guard against negatively
                    // margined non-sticky siblings overlapping `[0, h_bot)` where full paint
                    // wouldn't clip until `shift > 0`.
                    let h_bot = self.node_target(h)[3];
                    let mut sib = h + 1;
                    while sib < self.tree.nodes.len() {
                        let sn = &self.tree.nodes[sib];
                        match sn.parent() {
                            Some(pr) if pr == viewport_idx => {
                                if !sn.hidden() && sn.sticky.is_none() && self.node_target(sib)[1] < h_bot - 1e-3 {
                                    return ScrollFadeCapture::INVALID;
                                }
                                sib = self.tree.subtree_end(sib) + 1;
                            }
                            Some(pr) if pr > viewport_idx => sib += 1,
                            _ => break,
                        }
                    }
                    ((frame[0] + inset - top).max(0.0), y_stick)
                }
                _ => return ScrollFadeCapture::INVALID,
            }
        } else {
            let Some(StickyTopPhase::Clamped { y_stick, .. }) = phase else {
                return ScrollFadeCapture::INVALID;
            };
            (raw_shift, y_stick)
        };
        let pad_bottom = if self.tree.nodes[viewport_idx].virtual_list() {
            0.0
        } else {
            self.node_inset(&self.tree.nodes[viewport_idx])[3]
        };
        if frame[3] + pad_bottom - (frame[0] + inset) < height {
            return ScrollFadeCapture::INVALID;
        }
        let im = *self.paint.inh_mod_of(&inh);
        let cold = *self.paint.inh_cold_of(&inh);
        let raw_top = cold.anchor_to[1] + (top + eff_shift - cold.anchor[1]) * im.scale;
        let raw_bottom = cold.anchor_to[1] + (top + eff_shift + height - cold.anchor[1]) * im.scale;
        let bottom = if !inh.snap_off()
            && !n.vis_flags.no_pixel_snap()
            && im.turn == 0
            && p.transform.rotate == 0.0
            && !crate::runtime::turn::has_presented_3d(&self.scene, n)
            && !n.vis.has_layer_affine()
            && crate::runtime::turn::presented_press_scale_xy(&self.scene, n, self.node_target(h)).is_none()
            && (im.scale - 1.0).abs() <= 1e-5
        {
            let mut rigid = inh.rigid;
            rigid[1] = self.sticky_pinned_base_y(viewport_idx).0;
            let exact = [0.0, grid(raw_top, s) * s, 0.0, grid(raw_bottom, s) * s];
            pixel_snap::snap(exact, [0.0; 4], rigid.map(|v| v * s), None, |_, c| c).0[3]
        } else {
            raw_bottom * s
        };
        let expected_top_px = (base_bounds.y * s).round();
        let eff_top_px = outer_clip_px[1].max(expected_top_px);
        if !bottom.is_finite()
            || !expected_top_px.is_finite()
            || !outer_clip_px[1].is_finite()
            || (bottom - bottom.round()).abs() > OVERLAP_EPS_PX
            || (eff_top_px - eff_top_px.round()).abs() > OVERLAP_EPS_PX
            || bottom < expected_top_px - OVERLAP_EPS_PX
            || outer_clip_px[1] > bottom + OVERLAP_EPS_PX
        {
            return ScrollFadeCapture::INVALID;
        }
        let top_inset_px = (bottom - expected_top_px).max(0.0).round();
        ScrollFadeCapture {
            valid: true,
            has_below_sticky_header: true,
            top_inset_px,
            top_hidden_origin_y: y_stick,
        }
    }

    fn certify_retained_scroll_fade(
        &self,
        cap: &OpenRetainedCapture,
        sf_cap: ScrollFadeCapture,
        inst_start: usize,
        painted_coverage: &mut PaintedCoverage,
    ) -> Result<Option<RetainedScrollFadeSpec>, (FallbackReason, bool)> {
        if !sf_cap.valid {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        if self.instances.len() <= inst_start {
            return Ok(None);
        }
        if painted_coverage.has_inner_layers_or_effects || painted_coverage.enclosing_layer_depth > 0 {
            return Err((FallbackReason::NonRectangularClip, true));
        }
        if painted_coverage.has_pose_blocking_descendants {
            return Err((FallbackReason::StickyOverlap, false));
        }
        let Some(node) = self.tree.nodes.get(cap.node_index) else {
            return Err((FallbackReason::NonRectangularClip, false));
        };
        if !is_certifiable_root_scroll_fade(node) {
            return Err((FallbackReason::NonRectangularClip, true));
        }
        let Some(st) = self.scroll.scrolls.get(&cap.root_node) else {
            return Err((FallbackReason::NonRectangularClip, false));
        };
        let s = cap.dpi_scale;
        if !st.max.is_finite() || !st.offset.is_finite() || !s.is_finite() || s <= 0.0 {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        let expected_top_px = (cap.base_bounds.y * s).round();
        let expected_bottom_px = (cap.base_bounds.bottom() * s).round();
        let header_inset_px = if sf_cap.has_below_sticky_header
            && sf_cap.top_inset_px.is_finite()
            && sf_cap.top_inset_px > 0.0
        {
            sf_cap.top_inset_px.round()
        } else {
            0.0
        };
        let rows_origin_px = expected_top_px + header_inset_px;
        if !all_finite(cap.outer_clip_px)
            || !expected_top_px.is_finite()
            || !expected_bottom_px.is_finite()
            || !rows_origin_px.is_finite()
            || cap.outer_clip_px[1] > rows_origin_px + OVERLAP_EPS_PX
            || cap.outer_clip_px[3] < expected_bottom_px - OVERLAP_EPS_PX
        {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        let vp_clip_px = [
            cap.outer_clip_px[0].max((cap.base_bounds.x * s).round()),
            cap.outer_clip_px[1].max(expected_top_px),
            cap.outer_clip_px[2].min((cap.base_bounds.right() * s).round()),
            expected_bottom_px,
        ];
        if vp_clip_px.iter().any(|v| !v.is_finite() || (v - v.round()).abs() > OVERLAP_EPS_PX)
            || vp_clip_px[2] <= vp_clip_px[0]
            || vp_clip_px[3] <= vp_clip_px[1]
        {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        let eff_top_px = vp_clip_px[1].round();
        let rows_y0 = rows_origin_px.max(eff_top_px).min(vp_clip_px[3]);
        // Inset relative to the visible outer clip (`scissor_px[1]`) so `rows_scissor_top_px`
        // and CPU composition do not double-count the header slice already clipped by ancestors.
        let top_inset_px = (rows_y0 - eff_top_px).max(0.0).round();
        let edges = node.scroll_edges;
        let style = edges.fade_style;
        let top_enabled = (!style.end_only || sf_cap.has_below_sticky_header) && edges.fade > 0.0;
        let (end_style, end_width) = style.edge(edges.fade, true);
        let bot_enabled = end_width > 0.0;
        if !top_enabled && !bot_enabled {
            return Ok(None);
        }
        if rows_y0 >= vp_clip_px[3] {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        let prefix = &self.instances[..inst_start];
        let top_w_px = if top_enabled { (edges.fade * s).clamp(0.0, 65504.0) } else { 0.0 };
        let bot_w_px = if bot_enabled { (end_width * s).clamp(0.0, 65504.0) } else { 0.0 };
        let top_fill = if top_w_px > 0.0 {
            let band = [
                vp_clip_px[0],
                rows_y0,
                vp_clip_px[2],
                (rows_y0 + top_w_px).ceil().min(vp_clip_px[3]),
            ];
            let (fill, bg_idx) = certify_prefix_backdrop_fill_at(prefix, band)
                .ok_or((FallbackReason::NonRectangularClip, true))?;
            if overlap::has_overlapping_drained_retained_sibling(self, inst_start, bg_idx, band, s) {
                return Err((FallbackReason::NonRectangularClip, false));
            }
            fill
        } else {
            [0.0; 4]
        };
        let bot_fill = if bot_w_px > 0.0 {
            let band = [
                vp_clip_px[0],
                (vp_clip_px[3] - bot_w_px).floor().max(rows_y0),
                vp_clip_px[2],
                vp_clip_px[3],
            ];
            let (fill, bg_idx) = certify_prefix_backdrop_fill_at(prefix, band)
                .ok_or((FallbackReason::NonRectangularClip, true))?;
            if overlap::has_overlapping_drained_retained_sibling(self, inst_start, bg_idx, band, s) {
                return Err((FallbackReason::NonRectangularClip, false));
            }
            fill
        } else {
            [0.0; 4]
        };
        if overlap::has_unisolated_sibling_overlap(self, cap, sf_cap, s) {
            return Err((FallbackReason::NonRectangularClip, false));
        }
        if self.tree.has_sticky {
            let stat_n = (cap.stationary.count as usize).min(crate::present::POSE_MAX_STATIONARY_SPANS);
            for &node_idx in &cap.stationary.nodes[..stat_n] {
                if let Some(d) = self.paint.drawn.get(node_idx).copied()
                    && d[3] > 0.0
                {
                    let hdr_top_px = d[1] * s;
                    let hdr_bot_px = (d[1] + d[3]) * s;
                    if bot_w_px > 0.0 && hdr_bot_px > vp_clip_px[3] - bot_w_px {
                        return Err((FallbackReason::NonRectangularClip, false));
                    }
                    if header_inset_px > 0.0
                        && self.tree.nodes.get(node_idx).and_then(|n| n.parent())
                            != Some(cap.node_index)
                        && hdr_top_px < rows_y0 - 0.5
                    {
                        return Err((FallbackReason::NonRectangularClip, false));
                    }
                }
            }
            if top_w_px > 0.0 {
                // `sticky_top_phase_for_node` measures `y_stick`/`y_push` from the scrollport's
                // unclipped top edge (`expected_top_px`), so keep the full header inset here.
                let top_inset_pt = f64::from(header_inset_px) / f64::from(s);
                let top_w_pt = f64::from(top_w_px) / f64::from(s);
                let drawn_y = (!matches!(st.drawn, crate::runtime::PixelHold::Unseen))
                    .then(|| st.drawn.y());
                let tb = &mut painted_coverage.threshold_bounds;
                for j in (cap.node_index + 1)..self.tree.nodes.len() {
                    if !self.is_descendant_of(j, cap.node_index) {
                        break;
                    }
                    let dn = &self.tree.nodes[j];
                    let Some(sticky) = dn.sticky.as_deref().filter(|_| !dn.hidden()) else {
                        continue;
                    };
                    let Some((StickyEdge::Top, inset, tail)) = sticky.vertical() else {
                        continue;
                    };
                    match self.sticky_top_phase_for_node(cap.node_index, j, st.offset, drawn_y) {
                        Ok(StickyTopPhase::Unstuck { y_stick }) => {
                            let eff = if tail { f64::from(inset - self.node_h(dn)) } else { f64::from(inset) };
                            let hi_clear = y_stick + eff - top_inset_pt - top_w_pt;
                            if hi_clear < tb.max_pt {
                                tb.max_pt = hi_clear;
                                tb.max_inclusive = false;
                            } else if hi_clear == tb.max_pt {
                                tb.max_inclusive = false;
                            }
                        }
                        Ok(StickyTopPhase::Pushed { y_push }) => {
                            if sticky.depth() > 0 {
                                return Err((FallbackReason::NonRectangularClip, false));
                            }
                            let eff = if tail { f64::from(inset - self.node_h(dn)) } else { f64::from(inset) };
                            let lo_clear = y_push + f64::from(self.node_h(dn)) + eff - top_inset_pt;
                            if lo_clear > tb.min_pt {
                                tb.min_pt = lo_clear;
                                tb.min_inclusive = false;
                            } else if lo_clear == tb.min_pt {
                                tb.min_inclusive = false;
                            }
                        }
                        Ok(StickyTopPhase::Clamped { .. }) => {}
                        Ok(StickyTopPhase::ClampedBoundary) | Err(()) => {
                            return Err((FallbackReason::NonRectangularClip, false));
                        }
                    }
                }
                if !tb.admits(st.offset) {
                    return Err((FallbackReason::NonRectangularClip, false));
                }
            }
        }
        let top = if top_enabled {
            RetainedScrollFadeEdge {
                width_pt: edges.fade,
                full_at_pt: style.full_at,
                feather: style.feather,
                linear: style.linear,
                backdrop_fill: top_fill,
            }
        } else {
            RetainedScrollFadeEdge::default()
        };
        let bottom = if bot_enabled {
            RetainedScrollFadeEdge {
                width_pt: end_width,
                full_at_pt: end_style.full_at,
                feather: end_style.feather,
                linear: end_style.linear,
                backdrop_fill: bot_fill,
            }
        } else {
            RetainedScrollFadeEdge::default()
        };
        Ok(Some(RetainedScrollFadeSpec {
            top,
            bottom,
            top_hidden_origin_y: sf_cap.top_hidden_origin_y,
            scroll_max_y: st.max,
            top_inset_px,
            dpi_scale: s,
        }))
    }

    fn abort_scroll_fade_capture_and_retry(
        &mut self,
        cap: OpenRetainedCapture,
        traits: LayerTraits,
        reason: FallbackReason,
        memoize: bool,
        memo_with_digest: bool,
    ) {
        if cap.cycles_active {
            self.paint.keep.or_insert().cycles.end_retained_capture(false);
        }
        self.invalidate_retained_keep_capture(&cap);
        let node_index = cap.node_index;
        if memoize && !self.subtree_has_transient_layer_motion(node_index) {
            let cur_scroll = self.baked_scroll_offset_for_capture(cap.root_node, &cap.spec);
            let half_span = [cap.base_bounds.w.max(1.0), cap.base_bounds.h.max(1.0)];
            let digest = memo_with_digest.then(|| {
                (
                    self.close_ineligible_memo_env(node_index),
                    self.close_ineligible_memo_digest(node_index),
                )
            });
            self.record_close_ineligible_memo(
                cap.spec.id,
                [cur_scroll.x, cur_scroll.y],
                half_span,
                traits,
                reason,
            );
            super::fallback::traits::set_close_ineligible_memo_flags(self, cap.spec.id, node_index);
            if let Some((env, d)) = digest {
                self.record_close_memo_digest(cap.spec.id, env, d);
            }
        }
        let layer_id = cap.spec.id;
        let pose = self
            .paint
            .present
            .as_deref()
            .map(|b| b.fallback_pose_for(&cap.spec))
            .unwrap_or(super::passthrough::IDENTITY_FALLBACK_POSE);
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.open_fallback_baked = None;
            if !bridge.fallback_fresh_ids.iter().any(|&(id, _)| id == layer_id) {
                bridge.fallback_fresh_ids.push((layer_id, reason));
            }
            bridge.retry_fallback_build = true;
            bridge.frame_captures.push(CapturedLayer::Fallback {
                id: layer_id,
                traits,
                reason,
                pose,
                duplicate_id: cap.duplicate_id,
            });
        }
    }
}

/// Extension methods implementing root 1D vertical `.scroll_fade(...)` certification on `RuntimeCore`.
#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintRetainedScrollFadeCoreExt {
    fn should_skip_retained_root_scroll_fade(&self, i: usize) -> bool;
    fn compute_root_scroll_fade_capture(&self, viewport_idx: usize, s: f32, outer_clip_px: [f32; 4], base_bounds: PresentRect) -> ScrollFadeCapture;
    fn certify_retained_scroll_fade(&self, cap: &OpenRetainedCapture, sf_cap: ScrollFadeCapture, inst_start: usize, painted_coverage: &mut PaintedCoverage) -> Result<Option<RetainedScrollFadeSpec>, (FallbackReason, bool)>;
    fn abort_scroll_fade_capture_and_retry(&mut self, cap: OpenRetainedCapture, traits: LayerTraits, reason: FallbackReason, memoize: bool, memo_with_digest: bool);
}
