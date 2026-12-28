//! Free paint helpers for rich-text block decorations, field carets, glyphs and rects.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod decorations;
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use decorations::fmt_u32_label;
#[doc(hidden)] pub use decorations::{TextPaint, emit_block_decorations, emit_line_fills};

#[doc(hidden)] pub use super::blend::{glyph_or_image, placed_image_flags, rect_inst};
#[doc(hidden)] pub use super::state::{
    own_paints, caret_center_offset_px, caret_pixel_rect, caret_radius_px, caret_vertical_span,
    caret_width_px, highlight_caret_style,
};

/// Pixel caret and logical-point IME area use the same shaped cursor geometry.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn input_caret(n: &Node, inset: [f32; 4], r: [f32; 4], scale: f32, s: f32, gliding: bool, redacted: bool, text: &TextSystem, edit: &mut selection::caret::TextInputState) -> Option<([f32; 4], [f32; 4])> {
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
    let bb = edit.single_line_caret_box(text, laid, input, redacted, caret_index(e, content), e.affinity, width_pt * s);
    let (cx, cy) = (x + bb.x0 * scale, y + bb.y0 * scale);
    let line_h = if bb.y1 > bb.y0 { bb.y1 - bb.y0 } else { spec.style.line_px() * s };
    let h = line_h * scale;
    let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
    let caret_rect = super::content::text::caret_shape::shaped_caret_rect(layout, if redacted { "" } else { content }, caret_index(e, content), spec.style.size, x, y, bb.x0, bb.y0, line_h, scale, s, glide_x, style);
    // The candidate window opens under the clause being converted, its left edge at the
    // clause's start, as it does in a native field; else at the caret.
    let area = if let Some((ta, tb)) = e.preedit_target() {
        let len = content.len();
        let start = e.display_preedit_start();
        let aff = e.affinity;
        let (a, b) = (
            layout.caret(start.saturating_add(ta).min(len), aff, 0.0),
            layout.caret(start.saturating_add(tb).min(len), aff, 0.0),
        );
        let (ax, ay) = (x + a.x0 * scale, y + a.y0 * scale);
        let w = if (b.y0 - a.y0).abs() < 0.5 && b.x0 > a.x0 { (b.x0 - a.x0) * scale } else { 2.0 * scale * s };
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
#[doc(hidden)] pub fn geometry_caret_pixel_rect(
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
#[doc(hidden)] pub fn fades(looping: Option<rune_motion::LoopSpec>) -> bool {
    matches!(looping.map(|l| l.kind), Some(rune_motion::LoopKind::Opacity { .. } | rune_motion::LoopKind::OpacityCycle(_) | rune_motion::LoopKind::Sequence(_)))
}

/// How a rotated leaf node rotates its own geometry directly about its pivot without allocating
/// an offscreen turned `Kind::Layer` pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DirectTurn {
    /// Pure vector-shape leaf (`El::shape` / `El::shape_with`, no box fill or border).
    Shape,
    /// Plain box leaf (solid fill and/or uniform solid border, no shape or children).
    /// `overlap` is true when both fill and border may paint on this frame.
    Box { overlap: bool },
}

/// Whether rotated node `i` is a pure vector-shape leaf or a plain box leaf whose geometry can
/// rotate directly about its pivot without allocating an offscreen turned `Kind::Layer` pass,
/// using `SlotTopo` when synchronized.
#[allow(clippy::too_many_arguments)]
pub(crate) fn can_direct_rotate_leaf_in(
    tree: &crate::runtime::types::TreeState,
    i: usize,
    next: Option<usize>,
    p: &rune_motion::Presented,
    rounded: Option<([f32; 4], [f32; 4])>,
    row_mask: f32,
    hairline_alpha: f32,
    scene: &Scene,
    has_focus_ring: bool,
) -> Option<DirectTurn> {
    let has_child = tree_has_any_child(tree, scene, i, next);
    can_direct_rotate_leaf_inner(tree.node(i), has_child, p, rounded, row_mask, hairline_alpha, scene, has_focus_ring)
}

#[allow(clippy::too_many_arguments)]
fn can_direct_rotate_leaf_inner(
    n: &Node,
    has_child: bool,
    p: &rune_motion::Presented,
    rounded: Option<([f32; 4], [f32; 4])>,
    row_mask: f32,
    hairline_alpha: f32,
    scene: &Scene,
    has_focus_ring: bool,
) -> Option<DirectTurn> {
    if !p.mask.is_none() || p.blur > 0.0 || row_mask >= 0.0 || n.vis_flags.cache()
        || has_focus_ring || n.matched.is_some() || n.collapsing() || has_child
    {
        return None;
    }
    let v = &n.vis;
    let common_ok = v.gradient.is_none() && v.radial.is_none() && v.outline.is_none()
        && v.shadows.is_empty() && v.icon.is_none() && v.pixels.is_none() && !v.has_surface()
        && v.grid.is_none() && v.effect.is_none() && v.backdrop_blur == 0.0
        && v.clip.is_none() && v.clip_radius.is_none() && v.cutouts.is_empty()
        && v.cold.get().is_none_or(|c| {
            c.dot_cycle.is_none() && c.glyph_run.is_none() && c.web_image.is_none() && c.shader.is_none() && c.mask.is_none() && c.motion_blur.is_none() && c.render_effect.is_none() && c.clip_corners.is_none() && c.growth_card.is_none()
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
            && v.border_width() == 0.0 && v.border_bottom.is_none() && v.border_linear.is_none() && v.group_border.is_none()
            && v.hover_border.is_none() && v.press_border.is_none();
        return pure_shape.then_some(DirectTurn::Shape);
    }
    let border_bottom_spring = store.has(n.id, P_BORDER_BOTTOM)
        && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
    if v.slant != 0.0
        || (n.vis_flags.continuous_corners() && (p.radius.0.iter().any(|&r| r > 0.0) || v.cold.get().is_some_and(|c| c.hover_radius.is_some_and(|r| r > 0.0) || c.group_radius.is_some_and(|r| r > 0.0))))
        || v.border_bottom.is_some() || v.border_linear.is_some() || border_bottom_spring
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


impl PaintHelpersCoreExt for RuntimeCore {
    /// How many separate things node `i` actively paints on this frame (live or animating fill,
    /// border, gradient, shape, grid/dot-cycle, image, shadows, words, or glyph effects).
    /// Unlike static [`own_paints`], configured-but-inert `hover_fill`/`hover_border`,
    /// `press_fill`/`press_border`, and `group_fill`/`group_border` are counted only while their
    /// interaction track is active (`> 0.0`) or color-animating, avoiding unnecessary
    /// `soft_fade_isolate` offscreen layers on resting interactive rows.
    fn live_own_paints(&self, i: usize, pinh_group: f32) -> usize {
        let n = self.tree.node(i);
        let v = &n.vis;
        let store = self.scene.store();
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let hov_v = if !focus_flat
            && (v.tracks_hover_paint() || store.is_animating(n.id, P_HOVER_C))
        {
            self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if v.tracks_press() || store.is_animating(n.id, P_PRESS_C) {
            self.scene_get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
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
                || v.border_linear.is_some()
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
            v.grid.is_some() || v.cold.get().is_some_and(|c| c.dot_cycle.is_some() || c.glyph_run.is_some()),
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

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintHelpersCoreExt {
    fn live_own_paints(&self, i: usize, pinh_group: f32) -> usize;
}

/// Whether `rect` (edges) lies a pixel or more inside the rounded rectangle `mask` (edges) with
/// corner `radii` `[tl, tr, br, bl]`, so that rounding the mask's corners can't touch it. The
/// inscribed radius-`e = corner_extent(radius)` circular corner lies inside both circular corners
/// (exact) and continuous corners (since `sd_continuous`'s polynomial factor `g(u) > 1.0`).
#[doc(hidden)] pub fn inside_rounded(rect: [f32; 4], mask: [f32; 4], radii: [f32; 4]) -> bool {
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
#[doc(hidden)] pub fn scale_about(rect: [f32; 4], origin: [f32; 2], r_origin: [f32; 2], k: f32) -> [f32; 4] {
    [origin[0] + (rect[0] - r_origin[0]) * k, origin[1] + (rect[1] - r_origin[1]) * k, rect[2] * k, rect[3] * k]
}

/// A glyph instance drawn `k` times its rasterized size about `origin`. An alpha glyph keeps
/// its atlas footprint in `uv.zw`, so the shader samples it filtered.
#[doc(hidden)] pub fn zoom_glyph(mut g: Instance, origin: [f32; 2], r_origin: [f32; 2], k: f32) -> Instance {
    if k == 1.0 && origin == r_origin { return g; }
    if g.kind() == Some(crate::render::Kind::Glyph) && g.radii[3] > 0.0 {
        // An outline glyph (`text::Outline`) magnifies its pen and pixel instead of its mask.
        g.radii = [origin[0] + (g.radii[0] - r_origin[0]) * k, origin[1] + (g.radii[1] - r_origin[1]) * k, g.radii[2], g.radii[3] * k];
    } else if g.kind() == Some(crate::render::Kind::Glyph) && g.uv[2] == 0.0 {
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


/// Whether the box `r` (`[x0, y0, x1, y1]` in physical pixels) has positive area and strictly
/// overlaps the intersection of `clip` and `vp`.
#[inline]
#[doc(hidden)] pub fn box_reaches_clip(r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> bool {
    let x0 = clip[0].max(vp[0]);
    let y0 = clip[1].max(vp[1]);
    let x1 = clip[2].min(vp[2]);
    let y1 = clip[3].min(vp[3]);
    r[2] > r[0] && r[3] > r[1] && x1 > x0 && y1 > y0 && r[2] > x0 && r[0] < x1 && r[3] > y0 && r[1] < y1
}

/// A misspelled word's marker: Chromium's red, on macOS a row of dots and elsewhere a wavy line.
/// (Linear light: #FF3B30 on macOS, #FF0000 elsewhere.)
#[doc(hidden)] pub const SPELLING: Color = if cfg!(target_os = "macos") { Color { r: 1.0, g: 0.0437, b: 0.0296, a: 1.0 } } else { Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 } };

/// One analytic 1-quad styled text-decoration line (`KIND_DASHED`, `uv.w > 0.5`).
#[doc(hidden)] pub fn deco_line_inst(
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
#[doc(hidden)] pub fn push_spelling_marker(out: &mut Vec<Instance>, x0: f32, x1: f32, y: f32, k: f32, color: [f32; 4], clip: [f32; 4], fade: [f32; 4]) {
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

/// Maximum stepped `DotCycle` wake cadence in Hz while rendering on `RendererKind::Cpu`.
///
/// GPU renderers (and macOS Core Animation offload) keep the cycle's full `effective_fps()`.
pub(crate) const CPU_DOT_CYCLE_MAX_HZ: f64 = 10.0;

/// Returns `(hz, interval_s)` for a stepped `DotCycle` wake, capping rates above
/// `CPU_DOT_CYCLE_MAX_HZ` on `RendererKind::Cpu` while leaving GPU and lower rates unchanged.
#[inline]
pub(crate) fn dot_cycle_wake_rate(spec: &crate::DotCycle, cpu: bool) -> Option<(f64, f64)> {
    let dt = spec.frame_interval()?;
    let hz = f64::from(spec.effective_fps());
    if cpu && hz > CPU_DOT_CYCLE_MAX_HZ {
        Some((CPU_DOT_CYCLE_MAX_HZ, 1.0 / CPU_DOT_CYCLE_MAX_HZ))
    } else {
        Some((hz, dt))
    }
}

/// Yields every live slot in `tree` in `walk_present().chain(exiting_slots())` order when `SlotTopo`
/// is synchronized, falling back to `tree.walk_nodes()` when `topo` is stale.
pub(crate) enum AllSlotsIter<'a> {
    Topo {
        pre: crate::runtime::types::PreorderIter<'a>,
        ex: crate::runtime::types::ExitingSlots<'a>,
    },
    Linear {
        tree: &'a crate::runtime::types::TreeState,
        cur: usize,
        end: usize,
    },
}

impl Iterator for AllSlotsIter<'_> {
    type Item = usize;
    #[inline(always)]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Topo { pre, ex } => pre.next().or_else(|| ex.next()),
            Self::Linear { tree, cur, end } => {
                while *cur < *end {
                    let i = *cur;
                    *cur += 1;
                    if tree.is_alive(i) {
                        return Some(i);
                    }
                }
                None
            }
        }
    }
}

#[inline(always)]
pub(crate) fn iter_all_slots(
    tree: &crate::runtime::types::TreeState,
) -> AllSlotsIter<'_> {
    if tree.topo_is_synced() {
        AllSlotsIter::Topo { pre: tree.walk_present(), ex: tree.exiting_slots() }
    } else {
        AllSlotsIter::Linear { tree, cur: 0, end: tree.slot_cap() }
    }
}

#[inline(always)] pub(crate) fn first_same_band_child(tree: &crate::runtime::types::TreeState, u: usize, band_present: bool) -> Option<usize> {
    let mut c = tree.first_child(u);
    while let Some(ch) = c { if !band_present || tree.is_present(ch) { return Some(ch); } c = tree.next_sibling(ch); }
    None
}
#[inline(always)] pub(crate) fn next_same_band_sibling(tree: &crate::runtime::types::TreeState, u: usize, band_present: bool) -> Option<usize> {
    let mut s = tree.next_sibling(u);
    while let Some(sib) = s { if !band_present || tree.is_present(sib) { return Some(sib); } s = tree.next_sibling(sib); }
    None
}
#[inline(always)] pub(crate) fn next_same_band_after(tree: &crate::runtime::types::TreeState, root: usize, band_present: bool, mut v: usize) -> Option<usize> {
    while v != root { if let Some(sib) = next_same_band_sibling(tree, v, band_present) { return Some(sib); } v = tree.parent_of(v)?; }
    None
}
#[inline(always)] fn next_same_band_step(tree: &crate::runtime::types::TreeState, root: usize, band_present: bool, u: usize) -> Option<usize> {
    first_same_band_child(tree, u, band_present).or_else(|| next_same_band_after(tree, root, band_present, u))
}
#[derive(Clone, Copy)] pub(crate) enum SameBandSubtree {
    Topo { root: usize, root_present: bool, cur: Option<usize> },
    Linear { root: usize, root_present: bool, cur: usize, end: usize },
}
impl SameBandSubtree {
    #[inline] pub(crate) fn new(tree: &crate::runtime::types::TreeState, root: usize) -> Self {
        if !tree.is_alive(root) { return Self::Linear { root, root_present: false, cur: 0, end: 0 }; }
        let root_present = tree.is_present(root);
        if tree.topo_is_synced() { Self::Topo { root, root_present, cur: Some(root) } } else { Self::Linear { root, root_present, cur: root, end: tree.slot_cap() } }
    }
    #[inline] pub(crate) fn descendants(tree: &crate::runtime::types::TreeState, root: usize) -> Self { let mut it = Self::new(tree, root); let _ = it.next(tree); it }
    #[inline] pub(crate) fn next(&mut self, tree: &crate::runtime::types::TreeState) -> Option<usize> {
        match self {
            Self::Topo { root, root_present, cur } => { let u = (*cur)?; *cur = next_same_band_step(tree, *root, *root_present, u); Some(u) }
            Self::Linear { root, root_present, cur, end } => {
                while *cur < *end {
                    let u = *cur; *cur += 1;
                    if !tree.is_alive(u) { continue; }
                    if u == *root || ((!*root_present || tree.is_present(u)) && tree.contains_descendant(*root, u)) { return Some(u); }
                    *cur = *end; return None;
                }
                None
            }
        }
    }
}
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline] pub(crate) fn subtree_len_and_dense(tree: &crate::runtime::types::TreeState, root: usize) -> (usize, bool) {
    let (mut len, mut dense, mut expected, mut it) = (0usize, true, root, SameBandSubtree::new(tree, root));
    while let Some(u) = it.next(tree) { if u != expected { dense = false; } expected = expected.saturating_add(1); len += 1; }
    (len, dense)
}
#[derive(Clone, Copy)] pub(crate) enum AllSlots {
    Topo { cur: Option<usize>, root: usize, exit_idx: usize },
    Linear { cur: usize, end: usize },
}
impl AllSlots {
    #[inline] pub(crate) fn new(tree: &crate::runtime::types::TreeState) -> Self {
        if tree.topo_is_synced() {
            let (root, cur) = tree.root_slot().filter(|&r| tree.is_present(r)).map_or((0, None), |r| (r, Some(r)));
            Self::Topo { cur, root, exit_idx: 0 }
        } else { Self::Linear { cur: 0, end: tree.slot_cap() } }
    }
    #[inline] pub(crate) fn peek(&self, tree: &crate::runtime::types::TreeState) -> Option<usize> {
        match *self {
            Self::Topo { cur, exit_idx, .. } => cur.or_else(|| tree.exiting_slots().nth(exit_idx)),
            Self::Linear { mut cur, end } => { while cur < end { if tree.is_alive(cur) { return Some(cur); } cur += 1; } None }
        }
    }
    #[inline] pub(crate) fn next(&mut self, tree: &crate::runtime::types::TreeState) -> Option<usize> {
        match self {
            Self::Topo { cur, root, exit_idx } => {
                if let Some(u) = *cur { *cur = next_same_band_step(tree, *root, true, u); return Some(u); }
                let u = tree.exiting_slots().nth(*exit_idx)?; *exit_idx += 1; Some(u)
            }
            Self::Linear { cur, end } => { while *cur < *end { let u = *cur; *cur += 1; if tree.is_alive(u) { return Some(u); } } None }
        }
    }
    #[inline] pub(crate) fn skip_after_current(&mut self, tree: &crate::runtime::types::TreeState, last: usize, len: usize, subtree_lens: &[u32]) {
        let mut rem = len.saturating_sub(1);
        if rem == 0 { return; }
        match self {
            Self::Topo { cur, root, exit_idx } => {
                if tree.is_present(last) && let Some(&sl) = subtree_lens.get(last) && (sl as usize) > 1 && (sl as usize) - 1 <= rem {
                    *cur = next_same_band_after(tree, *root, true, last); rem -= (sl as usize) - 1;
                }
                while rem > 0 {
                    let Some(u) = *cur else { *exit_idx = exit_idx.saturating_add(rem); break; };
                    if let Some(&sl) = subtree_lens.get(u) && sl > 0 && (sl as usize) <= rem { *cur = next_same_band_after(tree, *root, true, u); rem -= sl as usize; }
                    else { *cur = next_same_band_step(tree, *root, true, u); rem -= 1; }
                }
            }
            Self::Linear { cur, end } => { while rem > 0 && *cur < *end { if tree.is_alive(*cur) { rem -= 1; } *cur += 1; } }
        }
    }
}

/// Whether `i` has any child (present or retained exiting), using `SlotTopo` in `O(1)` when
/// synchronized and falling back to the legacy contiguous + `scene.exiting()` probe.
#[inline]
pub(crate) fn tree_has_any_child(
    tree: &crate::runtime::types::TreeState,
    scene: &Scene,
    i: usize,
    next: Option<usize>,
) -> bool {
    if tree.topo_is_synced() {
        return tree.first_child(i).is_some();
    }
    next.is_some_and(|j| tree.node(j).parent() == Some(i))
        || tree.get_node(i + 1).is_some_and(|c| c.parent() == Some(i))
        || scene.exiting().iter().any(|&eid| {
            tree.slot_of_id(eid)
                .is_some_and(|ci| tree.node(ci).parent() == Some(i))
        })
}

/// Whether `i` has a child in the same presence band (excluding retained exiting tail children
/// when `i` is present), using `SlotTopo` when synchronized and `i + 1` otherwise.
#[inline]
pub(crate) fn tree_has_child(tree: &crate::runtime::types::TreeState, i: usize) -> bool {
    if tree.topo_is_synced() {
        let present = tree.is_present(i);
        tree.children(i).any(|c| !(present && tree.is_exiting(c)))
    } else {
        tree.get_node(i + 1).is_some_and(|c| c.parent() == Some(i))
    }
}

/// Exclusive end index one past `i`'s contiguous pre-order subtree (`tree.slot_cap()` if OOB).
#[inline]
pub(crate) fn tree_subtree_end_excl(tree: &crate::runtime::types::TreeState, i: usize) -> usize {
    let n = tree.slot_cap();
    if !tree.is_alive(i) { n } else { (tree.subtree_end(i) + 1).min(n) }
}

/// Returns `i`'s sole direct child in the same presence band (excluding retained exiting tail
/// children when `i` is present), or `None` when `i` has zero or multiple children.
#[inline]
pub(crate) fn tree_sole_child(tree: &crate::runtime::types::TreeState, i: usize) -> Option<usize> {
    if tree.topo_is_synced() {
        let present = tree.is_present(i);
        let mut it = tree.children(i).filter(|&c| !(present && tree.is_exiting(c)));
        let first = it.next()?;
        it.next().is_none().then_some(first)
    } else {
        let c = i.checked_add(1)?;
        (tree.is_alive(c)
            && tree.parent_of(c) == Some(i)
            && tree.subtree_end(c) == tree.subtree_end(i))
        .then_some(c)
    }
}

/// Whether `i` has any direct child (present or retained exiting), using `SlotTopo` in `O(1)`
/// when synchronized and `i + 1` otherwise.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
pub(crate) fn tree_has_child_any_band(tree: &crate::runtime::types::TreeState, i: usize) -> bool {
    if tree.topo_is_synced() {
        tree.first_child(i).is_some()
    } else {
        tree.parent_of(i + 1) == Some(i)
    }
}

/// A slide loop that moves only sideways (`y == 0`).
#[inline]
pub(crate) fn sideways_slide(spec: Option<&rune_motion::LoopSpec>) -> bool {
    matches!(
        spec.map(|l| l.kind),
        Some(
            rune_motion::LoopKind::Slide { from, to }
                | rune_motion::LoopKind::SlideEased { from, to, .. }
                | rune_motion::LoopKind::SlidePaced { from, to, .. }
        ) if from[1] == 0.0 && to[1] == 0.0
    )
}

/// Whether `i` is a clipping sideways-sliding window whose sole same-band child also slides
/// sideways with an active loop track.
#[inline]
pub(crate) fn is_slide_pair(
    tree: &crate::runtime::types::TreeState,
    motion: &crate::runtime::tracks::MotionState,
    i: usize,
) -> bool {
    if motion.loops_is_empty() {
        return false;
    }
    let n = tree.node(i);
    if n.vis.clip.is_none() || !sideways_slide(n.looping.as_deref()) || !motion.has_loop(n.id) {
        return false;
    }
    tree_sole_child(tree, i).is_some_and(|counter| {
        let c = tree.node(counter);
        sideways_slide(c.looping.as_deref()) && motion.has_loop(c.id)
    })
}

/// Whether `cur` or an ancestor clips along X before encountering any looping node.
#[inline]
pub(crate) fn has_stationary_clip_ancestor(
    tree: &crate::runtime::types::TreeState,
    mut cur: Option<usize>,
) -> bool {
    while let Some(p) = cur {
        let pn = tree.node(p);
        if pn.looping.is_some() {
            return false;
        }
        if pn.vis.clip.is_some() && pn.vis.clip_axes.x() {
            return true;
        }
        cur = pn.parent();
    }
    false
}

/// Whether `child` is the first child of `parent` (excluding retained exiting tail children when
/// `parent` is present), using `SlotTopo` when synchronized and `parent + 1 == child` otherwise.
#[inline]
pub(crate) fn is_first_child(
    tree: &crate::runtime::types::TreeState,
    parent: usize,
    child: usize,
) -> bool {
    if tree.topo_is_synced() {
        let parent_present = tree.is_present(parent);
        tree.children(parent)
            .find(|&c| !(parent_present && tree.is_exiting(c)))
            == Some(child)
    } else {
        parent + 1 == child
    }
}

#[inline(always)]
fn rev_preorder_first(tree: &crate::runtime::types::TreeState, mut u: usize) -> usize {
    while let Some(c) = tree.children_rev(u).find(|&c| !tree.is_exiting(c)) {
        u = c;
    }
    u
}

#[inline(always)]
fn rev_preorder_next(
    tree: &crate::runtime::types::TreeState,
    root: usize,
    cur: usize,
) -> Option<usize> {
    if cur == root {
        return None;
    }
    let mut prev = tree.prev_sibling(cur);
    while let Some(s) = prev {
        if !tree.is_exiting(s) {
            return Some(rev_preorder_first(tree, s));
        }
        prev = tree.prev_sibling(s);
    }
    tree.parent_of(cur)
}

/// Stackless reverse traversal over all slots: retained exiting tail in reverse, then the
/// present subtree in reverse pre-order (strictly child-before-parent), falling back to
/// `(0..nodes.len()).rev()` when `SlotTopo` is stale.
pub(crate) enum RevAllSlots<'a> {
    Topo { ex: crate::runtime::types::ExitingSlots<'a>, root: usize, cur: Option<usize> },
    Linear(usize),
}

impl<'a> RevAllSlots<'a> {
    #[inline]
    pub(crate) fn new(tree: &'a crate::runtime::types::TreeState) -> Self {
        if tree.topo_is_synced() {
            let ex = tree.exiting_slots();
            let (root, cur) = match tree.root_slot().filter(|&r| tree.is_present(r)) {
                Some(r) => (r, Some(rev_preorder_first(tree, r))),
                None => (0, None),
            };
            Self::Topo { ex, root, cur }
        } else {
            Self::Linear(tree.slot_cap())
        }
    }

    #[inline(always)]
    pub(crate) fn next(&mut self, tree: &crate::runtime::types::TreeState) -> Option<usize> {
        match self {
            Self::Topo { ex, root, cur } => {
                if let Some(i) = ex.next_back() {
                    return Some(i);
                }
                let i = (*cur)?;
                *cur = rev_preorder_next(tree, *root, i);
                Some(i)
            }
            Self::Linear(n) => {
                while *n > 0 {
                    *n -= 1;
                    if tree.is_alive(*n) {
                        return Some(*n);
                    }
                }
                None
            }
        }
    }
}
