//! Free paint helpers for rich-text block decorations, field carets, glyphs and rects.
use super::*;

mod decorations;
pub(in crate::runtime::paint) use decorations::fmt_u32_label;
pub(in crate::runtime) use decorations::{TextPaint, emit_block_decorations, emit_line_fills};

/// Converts a collapsed [`TextHighlight`](crate::TextHighlight) caret marker into a sanitized
/// non-pulsing [`CaretStyle`](crate::CaretStyle) so paint and layout queries share exact bar
/// width, vertical inset, centering, and corner radius.
#[inline]
pub(in crate::runtime) fn highlight_caret_style(h: &crate::text::TextHighlight) -> crate::CaretStyle {
    crate::CaretStyle {
        width: h.caret_width,
        inset: h.caret_inset,
        radius: h.radius,
        pulse: None,
    }
    .sanitized()
}

/// Painted caret bar width in device pixels for `style` at element scale `scale` and display
/// scale `s`, applying integer pixel snapping at `scale == 1` and a `1 px` floor.
#[inline]
pub(in crate::runtime) fn caret_width_px(
    style: Option<crate::CaretStyle>,
    scale: f32,
    s: f32,
) -> f32 {
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    if (scale - 1.0).abs() <= 1e-5 {
        (width_pt * s).round().max(1.0)
    } else {
        (width_pt * s * scale).max(1.0)
    }
}

/// Horizontal centering shift (in device px or logical points matching `caret_w`'s units) for a
/// custom-width caret. Returns `0.0` at the default 1.5 pt width so existing carets stay exact.
#[inline]
pub(in crate::runtime) fn caret_center_offset_px(style: Option<crate::CaretStyle>, caret_w: f32) -> f32 {
    if style.is_some_and(|st| (st.width - crate::CaretStyle::DEFAULT_WIDTH).abs() > 1e-6) {
        caret_w * 0.5
    } else {
        0.0
    }
}

/// Applies the built-in 10% top/bottom line-box trim plus any extra [`crate::CaretStyle::inset`],
/// clamping so the caret stays vertically centered with height at least `min(base_h, 1.0)` px.
#[inline]
pub(in crate::runtime) fn caret_vertical_span(
    cy: f32,
    h: f32,
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> (f32, f32) {
    let base_inset = h * 0.1;
    let base_h = h * 0.8;
    let extra_pt = style.map_or(0.0, |st| st.inset);
    if extra_pt <= 0.0 {
        return (cy + base_inset, base_h);
    }
    let max_extra = (base_h - 1.0).max(0.0) * 0.5;
    let extra = (extra_pt * s * scale).clamp(0.0, max_extra);
    (cy + base_inset + extra, (base_h - 2.0 * extra).max(base_h.min(1.0)))
}

/// Computes the painted caret rectangle `[x, y, w, h]` in device pixels from layout origin
/// `(origin_x, origin_y)` (device px), unscaled layout-space caret top-left `(bb_x0, bb_y0)` and
/// `line_h`, element scale `scale`, display scale `s`, optional glide `glide_x`, and `style`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::runtime) fn caret_pixel_rect(
    origin_x: f32,
    origin_y: f32,
    bb_x0: f32,
    bb_y0: f32,
    line_h: f32,
    scale: f32,
    s: f32,
    glide_x: Option<f32>,
    style: Option<crate::CaretStyle>,
) -> [f32; 4] {
    let caret_w = caret_width_px(style, scale, s);
    let half = caret_center_offset_px(style, caret_w);
    let unshifted_x = bb_x0 * scale;
    let local_x = if half > 0.0 { (unshifted_x - half).max(0.0) } else { unshifted_x };
    let cx = origin_x + local_x;
    let caret_x = if (scale - 1.0).abs() <= 1e-5 {
        let gx = glide_x.unwrap_or(0.0);
        (cx - gx).round() + gx
    } else {
        cx
    };
    let cy = origin_y + bb_y0 * scale;
    let (caret_y, caret_h) = caret_vertical_span(cy, line_h * scale, scale, s, style);
    [caret_x, caret_y, caret_w, caret_h]
}

/// Corner radius in device pixels for a painted caret rect, capped at half the shorter edge so
/// radii `>= width * 0.5` yield pill caps.
#[inline]
pub(in crate::runtime) fn caret_radius_px(
    rect: [f32; 4],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> f32 {
    let radius_pt = style.map_or(0.0, |st| st.radius);
    if radius_pt <= 0.0 {
        return 0.0;
    }
    (radius_pt * s * scale).clamp(0.0, rect[2].min(rect[3]).max(0.0) * 0.5)
}

/// Pixel caret and logical-point IME area use the same shaped cursor geometry.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn input_caret(n: &Node, inset: [f32; 4], r: [f32; 4], scale: f32, s: f32, gliding: bool, redacted: bool, text: &TextSystem, edit: &mut selection::caret::TextInputState) -> Option<([f32; 4], [f32; 4])> {
    let (spec, laid, input) = (n.text()?, n.text_layout()?, n.input.as_ref()?);
    let layout = laid.view();
    let e = &input.edit;
    let content = spec.display_str(Some(input));
    let style = input.caret_style;
    if let Some(g) = input.geometry.as_deref() {
        return geometry_caret(g, content, e, r, scale, s, style);
    }
    let redacted = redacted || spec.redacted;
    let ins = inset.map(|v| v * scale * s);
    let (x0, x1) = (r[0] + ins[0], r[2] - ins[2]);
    let (y0, y1) = (r[1] + ins[1], r[3] - ins[3]);
    // The text scales with its box, so the caret does too.
    let mut x = text_x_flow(spec, x0, x1, text_width(layout.full_width() * scale), layout, scale);
    let y = text_y(spec, y0, y1, text_height(spec, layout, s) * scale);
    if input.single_line && (laid.single().is_some() || laid.custom().is_some()) {
        x -= single_line_scroll(edit, text, &n.path, input, content, laid, redacted, false, s, (x1 - x0) / scale.max(1e-4)) * scale;
    }
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let bb = edit.single_line_caret_box(text, laid, input, redacted, caret_index(e, content), crate::text::affinity_to_parley(e.affinity), width_pt * s);
    let (cx, cy) = (x + bb.x0 as f32 * scale, y + bb.y0 as f32 * scale);
    let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
    let h = line_h * scale;
    let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
    let caret_rect = caret_pixel_rect(x, y, bb.x0 as f32, bb.y0 as f32, line_h, scale, s, glide_x, style);
    // The candidate window opens under the clause being converted, its left edge at the
    // clause's start, as it does in a native field; else at the caret.
    let area = if let Some((ta, tb)) = e.preedit_target() {
        let len = content.len();
        let start = e.display_preedit_start();
        let aff = crate::text::affinity_to_parley(e.affinity);
        let (a, b) = (
            layout.caret(start.saturating_add(ta).min(len), aff, 0.0),
            layout.caret(start.saturating_add(tb).min(len), aff, 0.0),
        );
        let (ax, ay) = (x + a.x0 as f32 * scale, y + a.y0 as f32 * scale);
        let w = if (b.y0 - a.y0).abs() < 0.5 && b.x0 > a.x0 { (b.x0 - a.x0) as f32 * scale } else { 2.0 * scale * s };
        [ax / s, ay / s, w / s, h / s]
    } else {
        [cx / s, cy / s, 2.0 * scale, h / s]
    };
    Some((caret_rect, area))
}

/// `input_caret` for a field the app lays out (`El::text_geometry`): the caret and the input
/// method's area from the app's lines, from the field's top-left `r` (device pixels).
fn geometry_caret(
    g: &[crate::el::TextGeometryLine],
    content: &str,
    e: &crate::edit::TextEdit,
    r: [f32; 4],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> Option<([f32; 4], [f32; 4])> {
    let at = |b: usize| crate::el::TextGeometryLine::caret(g, content, b.min(content.len()));
    let px = |v: f32| v * scale * s;
    let [gx, gy, gh] = at(caret_index(e, content))?;
    let (cx, cy, h) = (r[0] + px(gx), r[1] + px(gy), px(gh));
    let point = |c: [f32; 3]| [(r[0] + px(c[0])) / s, (r[1] + px(c[1])) / s];
    // Under the clause being converted, its left edge at the clause's start, as in a native field.
    // The clause's end on the line it ends, even where that line breaks.
    let end = |b: usize| crate::el::TextGeometryLine::caret_end(g, content, b.min(content.len()));
    let area = match e.preedit_target().map(|(ta, tb)| {
        let start = e.display_preedit_start();
        let (sa, sb) = (start.saturating_add(ta), start.saturating_add(tb));
        (at(sa), if tb > ta { end(sb) } else { at(sb) })
    }) {
        Some((Some(a), Some(b))) if (a[1] - b[1]).abs() < 0.5 && b[0] > a[0] => { let p = point(a); [p[0], p[1], (b[0] - a[0]) * scale, a[2] * scale] }
        Some((Some(a), _)) => { let p = point(a); [p[0], p[1], 2.0 * scale, a[2] * scale] }
        _ => [cx / s, cy / s, 2.0 * scale, h / s],
    };
    Some((geometry_caret_pixel_rect(r, [gx, gy, gh], scale, s, style), area))
}

/// Computes the painted caret rectangle `[x, y, w, h]` in device pixels for an `El::text_geometry`
/// caret metric `[gx, gy, gh]` (field-local logical points) inside field rect `r` (device px).
#[inline]
pub(in crate::runtime::paint) fn geometry_caret_pixel_rect(
    r: [f32; 4],
    caret: [f32; 3],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> [f32; 4] {
    let [gx, gy, gh] = caret;
    let (px_x, cy, h) = (gx * scale * s, r[1] + gy * scale * s, gh * scale * s);
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = (width_pt * s * scale).max(1.0);
    let half = caret_center_offset_px(style, caret_w);
    let caret_x = if half > 0.0 { r[0] + (px_x - half).max(0.0) } else { r[0] + px_x };
    let (caret_y, caret_h) = caret_vertical_span(cy, h, scale, s, style);
    [caret_x, caret_y, caret_w, caret_h]
}

/// Whether `looping`'s sampled value multiplies the element's opacity.
pub(in crate::runtime) fn fades(looping: Option<rune_motion::LoopSpec>) -> bool {
    matches!(looping.map(|l| l.kind), Some(rune_motion::LoopKind::Opacity { .. } | rune_motion::LoopKind::OpacityCycle(_) | rune_motion::LoopKind::Sequence(_)))
}

/// How a rotated leaf node rotates its own geometry directly about its pivot without allocating
/// an offscreen turned `Kind::Layer` pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum DirectTurn {
    /// Pure vector-shape leaf (`El::shape` / `El::shape_with`, no box fill or border).
    Shape,
    /// Plain box leaf (solid fill and/or uniform solid border, no shape or children).
    /// `overlap` is true when both fill and border may paint on this frame.
    Box { overlap: bool },
}

/// Whether rotated node `i` is a pure vector-shape leaf or a plain box leaf whose geometry can
/// rotate directly about its pivot without allocating an offscreen turned `Kind::Layer` pass.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn can_direct_rotate_leaf(
    nodes: &[Node],
    i: usize,
    next: Option<usize>,
    p: &rune_motion::Presented,
    rounded: Option<([f32; 4], [f32; 4])>,
    row_mask: f32,
    hairline_alpha: f32,
    scene: &Scene,
    node_index: &node_index::NodeIndex,
    has_focus_ring: bool,
) -> Option<DirectTurn> {
    let n = &nodes[i];
    if !p.mask.is_none() || p.blur > 0.0 || row_mask >= 0.0 || n.vis_flags.cache()
        || has_focus_ring || n.matched.is_some() || n.collapsing()
    {
        return None;
    }
    if next.is_some_and(|j| nodes[j].parent() == Some(i))
        || nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
        || scene.exiting().iter().any(|&eid| node_index.get(&eid).is_some_and(|&ci| nodes[ci].parent() == Some(i)))
    {
        return None;
    }
    let v = &n.vis;
    let common_ok = v.gradient.is_none() && v.radial.is_none() && v.outline.is_none()
        && v.shadows.is_empty() && v.icon.is_none() && v.pixels.is_none() && !v.has_surface()
        && v.grid.is_none() && v.effect.is_none() && v.backdrop_blur == 0.0
        && v.clip.is_none() && v.clip_radius.is_none() && v.cutouts.is_empty()
        && v.cold.get().is_none_or(|c| {
            c.dot_cycle.is_none() && c.web_image.is_none() && c.shader.is_none() && c.mask.is_none() && c.motion_blur.is_none() && c.clip_corners.is_none() && c.growth_card.is_none()
        })
        && n.text().is_none() && n.input.is_none() && n.material.is_none() && n.native_view.is_none() && n.sticky.is_none()
        && n.focus.get().is_none_or(|f| {
            !f.enabled && f.fill.is_none() && f.highlight.is_none() && f.border.is_none()
                && f.ring.is_none() && f.ring_for.is_none() && !f.within
        });
    if !common_ok {
        return None;
    }
    let store = scene.store();
    if v.has_shape() {
        let pure_shape = rounded.is_none()
            && !store.is_animating(n.id, P_FILL) && !store.is_animating(n.id, P_BORDER)
            && !store.is_animating(n.id, P_HOVER_C) && !store.is_animating(n.id, P_PRESS_C)
            && v.fill.a == 0.0 && v.group_fill.is_none() && v.hover_fill.is_none()
            && v.press_fill.is_none() && v.hover().a == 0.0 && v.press().a == 0.0
            && v.border_width() == 0.0 && v.border_bottom.is_none() && v.group_border.is_none()
            && v.hover_border.is_none() && v.press_border.is_none();
        return pure_shape.then_some(DirectTurn::Shape);
    }
    let border_bottom_spring = store.has(n.id, P_BORDER_BOTTOM)
        && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
    if v.slant != 0.0
        || (n.vis_flags.continuous_corners() && (p.radius.0.iter().any(|&r| r > 0.0) || v.cold.get().is_some_and(|c| c.hover_radius.is_some_and(|r| r > 0.0) || c.group_radius.is_some_and(|r| r > 0.0))))
        || v.border_bottom.is_some() || border_bottom_spring
        || v.border_sides.is_some() || v.border_dash.is_some()
    {
        return None;
    }
    let may_fill = v.fill.a > 0.0 || v.hover().a > 0.0 || v.press().a > 0.0
        || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0)
        || v.press_fill.is_some_and(|c| c.a > 0.0)
        || store.is_animating(n.id, P_FILL) || store.is_animating(n.id, P_HOVER_C)
        || store.is_animating(n.id, P_PRESS_C);
    let may_border = v.border_width() > 0.0
        && (v.border().a > 0.0 || v.group_border.is_some_and(|c| c.a > 0.0)
            || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0)
            || store.is_animating(n.id, P_BORDER));
    let overlap = may_fill && may_border;
    if overlap && (v.paint_alpha < 0.999 || hairline_alpha < 0.999) {
        return None;
    }
    Some(DirectTurn::Box { overlap })
}

/// How many separate things node `n` paints itself (fill, border, gradient, shape, image,
/// shadows, words), which can lie one over another.
pub(in crate::runtime) fn own_paints(n: &Node) -> usize {
    let v = &n.vis;
    [
        v.fill.a > 0.0 || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0) || v.press_fill.is_some_and(|c| c.a > 0.0),
        v.border_width() > 0.0 && (v.border().a > 0.0 || v.border_bottom.is_some() || v.group_border.is_some_and(|c| c.a > 0.0) || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0)),
        v.gradient.is_some() || v.radial.is_some() || v.has_surface(),
        v.has_shape(),
        v.grid.is_some() || v.cold.get().is_some_and(|c| c.dot_cycle.is_some()),
        v.pixels.is_some(),
        !v.shadows.is_empty(),
        n.text().is_some(),
        n.text_spec().is_some_and(TextSpec::has_glyph_effects),
    ].into_iter().filter(|&b| b).count()
}

impl RuntimeCore {
    /// How many separate things node `i` actively paints on this frame (live or animating fill,
    /// border, gradient, shape, grid/dot-cycle, image, shadows, words, or glyph effects).
    /// Unlike static [`own_paints`], configured-but-inert `hover_fill`/`hover_border`,
    /// `press_fill`/`press_border`, and `group_fill`/`group_border` are counted only while their
    /// interaction track is active (`> 0.0`) or color-animating, avoiding unnecessary
    /// `soft_fade_isolate` offscreen layers on resting interactive rows.
    pub(in crate::runtime) fn live_own_paints(&self, i: usize, pinh_group: f32) -> usize {
        let n = &self.tree.nodes[i];
        let v = &n.vis;
        let store = self.scene.store();
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let hov_v = if !focus_flat
            && (v.tracks_hover_paint() || store.is_animating(n.id, P_HOVER_C))
        {
            self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if v.tracks_press() || store.is_animating(n.id, P_PRESS_C) {
            self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (group_fill, group_border) =
            v.cold.get().map_or((None, None), |c| (c.group_fill, c.group_border));
        let grp_v = if group_fill.is_some() || group_border.is_some() {
            group_paint_lit(
                &self.scene,
                self.kbd.focus.keyboard(),
                self.kbd.focus.path(),
                n,
                pinh_group,
            )
        } else {
            0.0
        };
        let focus_ring = (n.focus.fill.is_some() || n.focus.border.is_some())
            && self.focus_ring_visible(i);
        let default_ring_for_i = (self.kbd.focus.keyboard() && self.focused_index() == Some(i))
            .then(|| self.default_ring_owner())
            .flatten();
        let active_focus_ring = self.node_focus_ring(i, default_ring_for_i);
        let has_outline = active_focus_ring
            .or(v.outline)
            .is_some_and(|ol| {
                let a = if active_focus_ring.is_some() {
                    ol.color.a
                } else {
                    self.color(n.id, P_OUTLINE, ol.color).a
                };
                ol.width > 0.0 && a > 0.0
            })
            || store.is_animating(n.id, P_OUTLINE);
        let has_fill = v.fill.a > 0.0
            || n.material.is_some()
            || store.is_animating(n.id, P_FILL)
            || (n.focus.highlight.is_some_and(|c| c.a > 0.0) && self.highlight_visible(i))
            || (focus_ring && n.focus.fill.is_some_and(|c| c.a > 0.0))
            || (hov_v > 0.0
                && (v.hover_fill.is_some_and(|c| c.a > 0.0)
                    || v.hover().a > 0.0
                    || store.is_animating(n.id, P_HOVER_C)))
            || (prs_v > 0.0
                && (v.press_fill.is_some_and(|c| c.a > 0.0)
                    || v.press().a > 0.0
                    || store.is_animating(n.id, P_PRESS_C)))
            || (grp_v > 0.0 && group_fill.is_some_and(|c| c.a > 0.0));
        let has_border = v.border_width() > 0.0
            && (v.border().a > 0.0
                || v.border_bottom.is_some()
                || store.is_animating(n.id, P_BORDER)
                || (store.has(n.id, P_BORDER_BOTTOM)
                    && store.is_animating(n.id, P_BORDER_BOTTOM))
                || (focus_ring && n.focus.border.is_some_and(|c| c.a > 0.0))
                || (hov_v > 0.0 && v.hover_border.is_some_and(|c| c.a > 0.0))
                || (prs_v > 0.0 && v.press_border.is_some_and(|c| c.a > 0.0))
                || (grp_v > 0.0 && group_border.is_some_and(|c| c.a > 0.0)));
        [
            has_fill,
            has_border,
            has_outline,
            v.gradient.is_some() || v.radial.is_some() || v.has_surface(),
            v.has_shape(),
            v.grid.is_some() || v.cold.get().is_some_and(|c| c.dot_cycle.is_some()),
            v.pixels.is_some() || v.cold.get().is_some_and(|c| c.web_image.is_some()),
            v.icon.is_some(),
            !v.shadows.is_empty(),
            n.text().is_some(),
            n.text_spec().is_some_and(TextSpec::has_glyph_effects),
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
    }
}

/// Whether `rect` (edges) lies a pixel or more inside the rounded rectangle `mask` (edges) with
/// corner `radii` `[tl, tr, br, bl]`, so that rounding the mask's corners can't touch it. The
/// inscribed radius-`e = corner_extent(radius)` circular corner lies inside both circular corners
/// (exact) and continuous corners (since `sd_continuous`'s polynomial factor `g(u) > 1.0`).
pub(in crate::runtime) fn inside_rounded(rect: [f32; 4], mask: [f32; 4], radii: [f32; 4]) -> bool {
    const AA: f32 = 1.0;
    if rect[2] <= rect[0] || rect[3] <= rect[1] { return true; }
    if rect[0] < mask[0] || rect[1] < mask[1] || rect[2] > mask[2] || rect[3] > mask[3] { return false; }
    let corners = [(mask[0], mask[1], 1.0, 1.0), (mask[2], mask[1], -1.0, 1.0), (mask[2], mask[3], -1.0, -1.0), (mask[0], mask[3], 1.0, -1.0)];
    corners.iter().zip(radii).all(|(&(cx, cy, sx, sy), radius)| {
        let e = crate::render::corner_extent(radius);
        [(rect[0], rect[1]), (rect[2], rect[1]), (rect[2], rect[3]), (rect[0], rect[3])].iter().all(|&(x, y)| {
            let (dx, dy) = ((x - cx) * sx, (y - cy) * sy);
            if dx >= e || dy >= e { return true; }
            (e - dx).hypot(e - dy) <= e - AA
        })
    })
}

/// `rect` (x, y, w, h) magnified `k` times from `r_origin` to `origin`.
pub(in crate::runtime) fn scale_about(rect: [f32; 4], origin: [f32; 2], r_origin: [f32; 2], k: f32) -> [f32; 4] {
    [origin[0] + (rect[0] - r_origin[0]) * k, origin[1] + (rect[1] - r_origin[1]) * k, rect[2] * k, rect[3] * k]
}

/// A glyph instance drawn `k` times its rasterized size about `origin`. An alpha glyph keeps
/// its atlas footprint in `uv.zw`, so the shader samples it filtered.
pub(in crate::runtime) fn zoom_glyph(mut g: Instance, origin: [f32; 2], r_origin: [f32; 2], k: f32) -> Instance {
    if k == 1.0 && origin == r_origin { return g; }
    if g.params[1] == KIND_GLYPH && g.radii[3] > 0.0 {
        // An outline glyph (`text::Outline`) magnifies its pen and pixel instead of its mask.
        g.radii = [origin[0] + (g.radii[0] - r_origin[0]) * k, origin[1] + (g.radii[1] - r_origin[1]) * k, g.radii[2], g.radii[3] * k];
    } else if g.params[1] == KIND_GLYPH && g.uv[2] == 0.0 {
        // A subpixel mask's footprint is three texels a pixel wide.
        (g.uv[2], g.uv[3]) = (g.rect[2] * if g.radii[0] > 0.5 { 3.0 } else { 1.0 }, g.rect[3]);
    }
    g.rect = [
        origin[0] + (g.rect[0] - r_origin[0]) * k,
        origin[1] + (g.rect[1] - r_origin[1]) * k,
        g.rect[2] * k,
        g.rect[3] * k,
    ];
    g
}

/// Base `KIND_IMAGE` flags for a placed atlas image (`IMAGE_FLAG_PREMULTIPLIED`,
/// `IMAGE_FLAG_DISPLAY_P3`, `IMAGE_FLAG_LINEAR`, `IMAGE_FLAG_BT2020`, and `IMAGE_FLAG_OPAQUE`).
#[inline]
pub(in crate::runtime) fn placed_image_flags(image: &crate::pixels::Placed) -> u32 {
    let mut flags = if image.premultiplied { crate::render::shader_consts::IMAGE_FLAG_PREMULTIPLIED } else { 0 };
    match image.gamut {
        crate::ColorGamut::DisplayP3 => flags |= crate::render::shader_consts::IMAGE_FLAG_DISPLAY_P3,
        crate::ColorGamut::Bt2020 => flags |= crate::render::shader_consts::IMAGE_FLAG_BT2020,
        _ => {}
    }
    if image.linear {
        flags |= crate::render::shader_consts::IMAGE_FLAG_LINEAR;
    }
    if image.opaque {
        flags |= crate::render::shader_consts::IMAGE_FLAG_OPAQUE;
    }
    flags
}

/// A text glyph's instance: alpha-atlas coverage tinted by `fill`, or a colour glyph's image
/// at `fill`'s alpha. None when the image atlas can't place it.
pub(in crate::runtime) fn glyph_or_image(q: &GlyphQuad, text: &TextSystem, images: &mut crate::pixels::ImageAtlas, fill: [f32; 4], clip: [f32; 4], fade: [f32; 4]) -> Option<Instance> {
    if q.color == 0 {
        let mut g = glyph(q, fill, clip, fade);
        g.params[3] = text.coverage_exponent(fill);
        return Some(g);
    }
    let image = images.place(text.color_glyph_opt(q.color)?, [q.rect[2], q.rect[3]])?;
    Some(Instance {
        rect: q.rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, fill[3]],
        border: [0.0; 4],
        params: [image.page as f32, KIND_IMAGE, placed_image_flags(&image) as f32, 1.0],
        uv: image.rect.map(|v| v as f32),
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    })
}

pub(in crate::runtime) fn rect_inst(rect: [f32; 4], fill: [f32; 4], radius: f32, clip: [f32; 4], fade: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [radius; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

/// Whether the box `r` (`[x0, y0, x1, y1]` in physical pixels) has positive area and strictly
/// overlaps the intersection of `clip` and `vp`.
#[inline]
pub(in crate::runtime) fn box_reaches_clip(r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> bool {
    let x0 = clip[0].max(vp[0]);
    let y0 = clip[1].max(vp[1]);
    let x1 = clip[2].min(vp[2]);
    let y1 = clip[3].min(vp[3]);
    r[2] > r[0] && r[3] > r[1] && x1 > x0 && y1 > y0 && r[2] > x0 && r[0] < x1 && r[3] > y0 && r[1] < y1
}

/// A misspelled word's marker: Chromium's red, on macOS a row of dots and elsewhere a wavy line.
/// (Linear light: #FF3B30 on macOS, #FF0000 elsewhere.)
pub(in crate::runtime) const SPELLING: Color = if cfg!(target_os = "macos") { Color { r: 1.0, g: 0.0437, b: 0.0296, a: 1.0 } } else { Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 } };

/// One analytic 1-quad styled text-decoration line (`KIND_DASHED`, `uv.w > 0.5`).
pub(in crate::runtime) fn deco_line_inst(
    rect: [f32; 4],
    fill: [f32; 4],
    pat: crate::text::DecoPattern,
    clip: [f32; 4],
    fade: [f32; 4],
) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [pat.thickness, KIND_DASHED, 0.0, 1.0],
        uv: [pat.period, pat.aux, pat.phase, pat.mode],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

/// The spelling marker from device x `x0` to `x1`, its top at `y`, `k` device px a point: on
/// macOS 3 pt dots every 4 pt, elsewhere Chromium's 1 pt line waving 2 pt down and back every 6 pt.
/// Emits a single analytic SDF `KIND_DASHED` quad per word segment.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_spelling_marker(out: &mut Vec<Instance>, x0: f32, x1: f32, y: f32, k: f32, color: [f32; 4], clip: [f32; 4], fade: [f32; 4]) {
    if x1 <= x0 || k <= 0.0 {
        return;
    }
    if cfg!(target_os = "macos") {
        let (d, step) = (3.0 * k, 4.0 * k);
        let count = ((x1 - x0 - d) / step).floor().max(0.0) as usize + 1;
        let span = (count - 1) as f32 * step + d;
        let x = x0 + ((x1 - x0) - span) * 0.5;
        let pat = crate::text::DecoPattern { mode: crate::text::DecoPattern::DOTTED, thickness: d, period: step, aux: 0.0, phase: (step - d) * 0.5 };
        out.push(deco_line_inst([x, y, span, d], color, pat, clip, fade));
        return;
    }
    let t = k.max(1.0).round();
    let start = x0.round();
    let w = (x1.round() - start).max(0.0);
    if w <= 0.0 {
        return;
    }
    let pat = crate::text::DecoPattern { mode: crate::text::DecoPattern::WAVY, thickness: t, period: (6.0 * k).max(1.0), aux: k, phase: 0.0 };
    out.push(deco_line_inst([start, y.round(), w, 2.0 * k + t], color, pat, clip, fade));
}
