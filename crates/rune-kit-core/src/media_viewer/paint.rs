//! Semantic theme snapshots and GPU [`Shape`] builders for normalized `[0.0, 1.0]` annotation
//! overlays, frame-ghosting opacity layers, eraser cursor preview, and A/B wipe chrome.

use rune::{Color, LineCap, Shape};

use super::annotation::{sample_ellipse_norm, visible_annotations_for_frame};
use super::math::{clamp_camera, media_to_screen};
use super::types::{
    AnnotationKind, AnnotationStroke, DEFAULT_STROKE_WIDTH, GhostConfig, MediaRect, MediaSlot,
    NormPoint, ViewerCamera, ViewerLayout, ViewerMode, WipeOrientation,
};
use crate::Kit;
use crate::timeline::Frame;

/// Semantic palette snapshot extracted from [`Kit`] so `Tx::live_only()` annotation/wipe
/// repaints never borrow `&Kit`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ViewerTheme {
    pub matte_bg: Color,
    pub stage_border: Color,
    pub wipe_line: Color,
    pub wipe_shadow: Color,
    pub wipe_handle_bg: Color,
    pub wipe_handle_border: Color,
    pub wipe_handle_glyph: Color,
    pub eraser_ring: Color,
    pub eraser_fill: Color,
    pub default_stroke: Color,
}

impl Default for ViewerTheme {
    fn default() -> Self {
        Self::from_kit(&Kit::neutral(true))
    }
}

impl ViewerTheme {
    /// Captures active semantic colours from `kit`.
    pub(crate) fn from_kit(kit: &Kit) -> Self {
        Self {
            matte_bg: kit.c.bg_deep,
            stage_border: kit.c.border_base,
            wipe_line: kit.c.text_strong,
            wipe_shadow: kit.alpha(kit.c.bg_deep, 0.72),
            wipe_handle_bg: kit.c.layer_02,
            wipe_handle_border: kit.c.border_strong,
            wipe_handle_glyph: kit.c.text_strong,
            eraser_ring: kit.c.text_strong,
            eraser_fill: kit.alpha(kit.c.danger.icon, 0.16),
            default_stroke: kit.c.danger.icon,
        }
    }
}

/// Filter controlling which [`MediaSlot`] annotations a given GPU overlay canvas paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlaySlotFilter {
    /// Paint `Shared` and `Primary` strokes (Single mode and Two-Up Pane A).
    PrimaryAndShared,
    /// Paint `Shared` and `Secondary` strokes (Two-Up Pane B).
    SecondaryAndShared,
    /// Paint only `Primary`-scoped strokes (SplitWipe Pane A clip).
    PrimaryOnly,
    /// Paint only `Secondary`-scoped strokes (SplitWipe Pane B clip).
    SecondaryOnly,
    /// Paint only `Shared` strokes (SplitWipe full-stage overlay).
    SharedOnly,
}

impl OverlaySlotFilter {
    #[inline]
    fn matches(self, slot: MediaSlot) -> bool {
        match self {
            Self::PrimaryAndShared => matches!(slot, MediaSlot::Primary | MediaSlot::Shared),
            Self::SecondaryAndShared => matches!(slot, MediaSlot::Secondary | MediaSlot::Shared),
            Self::PrimaryOnly => slot == MediaSlot::Primary,
            Self::SecondaryOnly => slot == MediaSlot::Secondary,
            Self::SharedOnly => slot == MediaSlot::Shared,
        }
    }
}

/// Inputs for building one stage-local normalized annotation overlay [`Shape`].
pub(crate) struct AnnotationPaintInput<'a> {
    pub annotations: &'a [AnnotationStroke],
    pub active_stroke: Option<&'a AnnotationStroke>,
    pub current_frame: Frame,
    pub ghost: &'a GhostConfig,
    pub stage_size: [f32; 2],
    pub camera: ViewerCamera,
    pub filter: OverlaySlotFilter,
    pub eraser_preview: Option<(NormPoint, f32)>,
    pub theme: ViewerTheme,
}

/// Paints all visible annotations (ordered ghosts-under-active), the live in-progress stroke, and
/// any active eraser preview ring into stage-local coordinates `[0..stage_w, 0..stage_h]`.
pub(crate) fn build_annotation_shape(mut buf: Shape, input: &AnnotationPaintInput<'_>) -> Shape {
    let [sw, sh] = input.stage_size;
    if !sw.is_finite() || !sh.is_finite() || sw <= 0.0 || sh <= 0.0 {
        return buf;
    }
    let local_stage = MediaRect::new(0.0, 0.0, sw, sh);
    let camera = clamp_camera(input.camera, 1.0, f32::MAX);
    let media_height_px = sh * camera.zoom;

    let visible = visible_annotations_for_frame(input.annotations, input.current_frame, input.ghost);
    for (stroke, vis) in visible {
        if !input.filter.matches(stroke.slot) {
            continue;
        }
        let base_color = vis.tint.unwrap_or(stroke.color);
        let alpha = sanitize_stroke_alpha(stroke.color.a, stroke.opacity, vis.opacity_scale);
        if alpha <= 0.002 {
            continue;
        }
        let color = base_color.alpha(alpha);
        let width_px = sanitize_stroke_width_px(stroke.stroke_width, media_height_px, sh);
        buf = paint_stroke_kind(buf, &stroke.kind, local_stage, camera, width_px, color);
    }

    if let Some(active) = input.active_stroke
        && input.filter.matches(active.slot)
    {
        let alpha = sanitize_stroke_alpha(active.color.a, active.opacity, 1.0);
        if alpha > 0.002 {
            let width_px = sanitize_stroke_width_px(active.stroke_width, media_height_px, sh);
            buf = paint_stroke_kind(
                buf,
                &active.kind,
                local_stage,
                camera,
                width_px,
                active.color.alpha(alpha),
            );
        }
    }

    if let Some((center, radius_norm)) = input.eraser_preview {
        let c = media_to_screen(center.xy(), local_stage, input.camera);
        let r_px = (radius_norm * media_height_px).max(3.0);
        let ring_pts = sample_screen_circle(c, r_px, 24);
        buf = buf.fill(ring_pts.clone(), input.theme.eraser_fill);
        buf = buf.stroke_with(ring_pts, true, 1.25, LineCap::Round, input.theme.eraser_ring);
    }

    buf
}

#[inline]
fn sanitize_stroke_alpha(color_a: f32, opacity: f32, scale: f32) -> f32 {
    let a = if color_a.is_finite() { color_a.clamp(0.0, 1.0) } else { 0.0 };
    let op = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
    let sc = if scale.is_finite() { scale.clamp(0.0, 1.0) } else { 0.0 };
    a * op * sc
}

#[inline]
fn sanitize_stroke_width_px(stroke_width: f32, media_height_px: f32, stage_height: f32) -> f32 {
    let norm = if stroke_width.is_finite() {
        stroke_width.max(0.0005)
    } else {
        DEFAULT_STROKE_WIDTH
    };
    let raw = norm * media_height_px;
    if raw.is_finite() { raw.max(1.0) } else { (DEFAULT_STROKE_WIDTH * stage_height).max(1.0) }
}

fn paint_stroke_kind(
    mut buf: Shape,
    kind: &AnnotationKind,
    stage: MediaRect,
    camera: ViewerCamera,
    width_px: f32,
    color: Color,
) -> Shape {
    match kind {
        AnnotationKind::Freehand(points) => {
            if points.is_empty() {
                return buf;
            }
            if points.len() == 1 {
                let p = media_to_screen(points[0].xy(), stage, camera);
                let dot_w = (width_px * (0.35 + 0.65 * points[0].pressure)).max(1.0);
                return buf.line(p, [p[0] + 0.1, p[1]], dot_w, LineCap::Round, color);
            }
            let uniform_pressure = points
                .first()
                .is_none_or(|first| points.iter().all(|p| (p.pressure - first.pressure).abs() < 0.03));
            if uniform_pressure {
                let p_scale = points.first().map_or(1.0, |p| 0.35 + 0.65 * p.pressure);
                let pts: Vec<[f32; 2]> =
                    points.iter().map(|p| media_to_screen(p.xy(), stage, camera)).collect();
                buf = buf.stroke(pts, (width_px * p_scale).max(1.0), color);
            } else {
                for seg in points.windows(2) {
                    let a = media_to_screen(seg[0].xy(), stage, camera);
                    let b = media_to_screen(seg[1].xy(), stage, camera);
                    let avg_p = 0.5 * (seg[0].pressure + seg[1].pressure);
                    let seg_w = (width_px * (0.35 + 0.65 * avg_p)).max(1.0);
                    buf = buf.line(a, b, seg_w, LineCap::Round, color);
                }
            }
            buf
        }
        AnnotationKind::Line { start, end } => {
            let a = media_to_screen(start.xy(), stage, camera);
            let b = media_to_screen(end.xy(), stage, camera);
            buf.line(a, b, width_px, LineCap::Round, color)
        }
        AnnotationKind::Arrow { start, end } => {
            let a = media_to_screen(start.xy(), stage, camera);
            let b = media_to_screen(end.xy(), stage, camera);
            buf = buf.line(a, b, width_px, LineCap::Round, color);
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1.0 {
                let ux = dx / len;
                let uy = dy / len;
                let head = (width_px * 3.8).max(8.0).min(len * 0.45);
                let wing = head * 0.48;
                let base_x = b[0] - ux * head;
                let base_y = b[1] - uy * head;
                let left = [base_x - uy * wing, base_y + ux * wing];
                let right = [base_x + uy * wing, base_y - ux * wing];
                buf = buf.stroke_with(vec![left, b, right], false, width_px, LineCap::Round, color);
            }
            buf
        }
        AnnotationKind::Rect { min, max } => {
            let p0 = media_to_screen([min.x, min.y], stage, camera);
            let p1 = media_to_screen([max.x, min.y], stage, camera);
            let p2 = media_to_screen([max.x, max.y], stage, camera);
            let p3 = media_to_screen([min.x, max.y], stage, camera);
            buf.stroke_with(vec![p0, p1, p2, p3], true, width_px, LineCap::Round, color)
        }
        AnnotationKind::Ellipse { center, radius } => {
            let mut pts = sample_ellipse_norm(*center, *radius, 32);
            if pts.len() > 2 {
                pts.pop();
            }
            for p in &mut pts {
                *p = media_to_screen(*p, stage, camera);
            }
            buf.stroke_with(pts, true, width_px, LineCap::Round, color)
        }
    }
}

fn sample_screen_circle(center: [f32; 2], radius: f32, segments: usize) -> Vec<[f32; 2]> {
    let count = segments.max(8);
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let theta = (i as f32 / count as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center[0] + radius * cos, center[1] + radius * sin]);
    }
    pts
}

/// Inputs for building the viewer chrome [`Shape`] (stage outlines and A/B wipe handle).
pub(crate) struct ChromePaintInput<'a> {
    pub layout: &'a ViewerLayout,
    pub wipe_orientation: WipeOrientation,
    pub wipe_hovered: bool,
    pub wipe_dragging: bool,
    pub theme: ViewerTheme,
}

/// Paints subtle aspect-locked stage framing and, in [`ViewerMode::SplitWipe`], the crisp A/B
/// divider line and interactive grab handle.
pub(crate) fn build_chrome_shape(mut buf: Shape, input: &ChromePaintInput<'_>) -> Shape {
    let [vw, vh] = input.layout.viewport;
    if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return buf;
    }

    // Subtle 1px stage outlines.
    buf = paint_rect_outline(buf, input.layout.primary.stage, 1.0, input.theme.stage_border);
    if input.layout.mode == ViewerMode::TwoUp
        && let Some(sec) = input.layout.secondary
    {
        buf = paint_rect_outline(buf, sec.stage, 1.0, input.theme.stage_border);
    }

    // Interactive A/B wipe divider and centre handle.
    if input.layout.mode == ViewerMode::SplitWipe
        && let (Some((a, b)), Some(handle)) = (input.layout.wipe_divider, input.layout.wipe_handle)
    {
        let line_w = if input.wipe_dragging { 2.5 } else { 1.5 };
        buf = buf.line(a, b, line_w + 2.0, LineCap::Butt, input.theme.wipe_shadow);
        buf = buf.line(a, b, line_w, LineCap::Butt, input.theme.wipe_line);

        let r = if input.wipe_dragging || input.wipe_hovered { 13.0 } else { 11.0 };
        let pill = [handle[0] - r, handle[1] - r, r * 2.0, r * 2.0];
        buf = buf.rounded_rect(pill, r, input.theme.wipe_handle_border);
        buf = buf.rounded_rect(
            [pill[0] + 1.5, pill[1] + 1.5, (pill[2] - 3.0).max(2.0), (pill[3] - 3.0).max(2.0)],
            (r - 1.5).max(0.0),
            input.theme.wipe_handle_bg,
        );

        let glyph = input.theme.wipe_handle_glyph;
        match input.wipe_orientation {
            WipeOrientation::Vertical => {
                // Left/right chevrons inside the handle.
                buf = buf.stroke_with(
                    vec![
                        [handle[0] - 2.5, handle[1] - 3.5],
                        [handle[0] - 5.5, handle[1]],
                        [handle[0] - 2.5, handle[1] + 3.5],
                    ],
                    false,
                    1.5,
                    LineCap::Round,
                    glyph,
                );
                buf = buf.stroke_with(
                    vec![
                        [handle[0] + 2.5, handle[1] - 3.5],
                        [handle[0] + 5.5, handle[1]],
                        [handle[0] + 2.5, handle[1] + 3.5],
                    ],
                    false,
                    1.5,
                    LineCap::Round,
                    glyph,
                );
            }
            WipeOrientation::Horizontal => {
                // Up/down chevrons inside the handle.
                buf = buf.stroke_with(
                    vec![
                        [handle[0] - 3.5, handle[1] - 2.5],
                        [handle[0], handle[1] - 5.5],
                        [handle[0] + 3.5, handle[1] - 2.5],
                    ],
                    false,
                    1.5,
                    LineCap::Round,
                    glyph,
                );
                buf = buf.stroke_with(
                    vec![
                        [handle[0] - 3.5, handle[1] + 2.5],
                        [handle[0], handle[1] + 5.5],
                        [handle[0] + 3.5, handle[1] + 2.5],
                    ],
                    false,
                    1.5,
                    LineCap::Round,
                    glyph,
                );
            }
        }
    }

    buf
}

fn paint_rect_outline(buf: Shape, rect: MediaRect, width: f32, color: Color) -> Shape {
    if rect.is_empty() {
        return buf;
    }
    let pts = vec![
        [rect.x, rect.y],
        [rect.right(), rect.y],
        [rect.right(), rect.bottom()],
        [rect.x, rect.bottom()],
    ];
    buf.stroke_with(pts, true, width, LineCap::Butt, color)
}