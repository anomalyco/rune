//! Semantic theme snapshots and live vector [`Shape`] builders for grid, edge, and overlay layers.

use rune::{Color, LineCap, Path, Shape};

use super::geometry::{
    edge_bounds, extract_path_subpaths, normalize_rect, projected_edge_path, rects_intersect,
};
use super::types::{
    DEFAULT_PORT_RADIUS, EdgeStyle, GraphEdge, GridStyle, PortSide, PortTone,
};
use crate::Kit;

/// Semantic palette snapshot extracted from [`Kit`] so live-only event handlers can repaint
/// vector layers (`grid_shape`, `edges_shape`, `overlay_shape`) without holding `&Kit`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NodeGraphTheme {
    pub grid: Color,
    pub edge_default: Color,
    pub edge_hover: Color,
    pub edge_selected: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
    pub marquee_fill: Color,
    pub marquee_border: Color,
}

impl Default for NodeGraphTheme {
    fn default() -> Self {
        Self::from_kit(&Kit::neutral(true))
    }
}

impl NodeGraphTheme {
    /// Captures the active semantic colours from `kit`.
    pub(crate) fn from_kit(kit: &Kit) -> Self {
        Self {
            grid: kit.alpha(kit.c.border_muted, 0.75),
            edge_default: kit.c.border_strong,
            edge_hover: kit.c.text_muted,
            edge_selected: kit.c.border_focus,
            accent: kit.c.icon_accent,
            success: kit.c.success.icon,
            warning: kit.c.warning.icon,
            danger: kit.c.danger.icon,
            info: kit.c.info.icon,
            marquee_fill: kit.alpha(kit.c.border_focus, 0.14),
            marquee_border: kit.c.border_focus,
        }
    }

    /// Maps a [`PortTone`] to its semantic foreground/stroke colour.
    pub(crate) fn tone(&self, tone: PortTone) -> Color {
        match tone {
            PortTone::Neutral => self.edge_default,
            PortTone::Accent => self.accent,
            PortTone::Success => self.success,
            PortTone::Warning => self.warning,
            PortTone::Danger => self.danger,
            PortTone::Info => self.info,
        }
    }
}

/// Resolves a [`PortTone`] against a [`Kit`] for node chrome and port dots.
pub(crate) fn kit_tone_color(kit: &Kit, tone: PortTone) -> Color {
    match tone {
        PortTone::Neutral => kit.c.icon_muted,
        PortTone::Accent => kit.c.icon_accent,
        PortTone::Success => kit.c.success.icon,
        PortTone::Warning => kit.c.warning.icon,
        PortTone::Danger => kit.c.danger.icon,
        PortTone::Info => kit.c.info.icon,
    }
}

/// Builds the viewport-space repeating dot or line background grid into `buf`.
pub(crate) fn build_grid_shape(
    mut buf: Shape,
    grid: GridStyle,
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    if vw <= 0.0 || vh <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return buf;
    }
    match grid {
        GridStyle::None => buf,
        GridStyle::Dots { spacing } => {
            paint_dots_grid(buf, [spacing, spacing], viewport, scale, origin_screen, color)
        }
        GridStyle::DotsXy { spacing } => {
            paint_dots_grid(buf, spacing, viewport, scale, origin_screen, color)
        }
        GridStyle::Lines { spacing } => {
            paint_lines_grid(buf, [spacing, spacing], viewport, scale, origin_screen, color)
        }
        GridStyle::LinesXy { spacing } => {
            paint_lines_grid(buf, spacing, viewport, scale, origin_screen, color)
        }
    }
}

fn paint_dots_grid(
    mut buf: Shape,
    spacing: [f32; 2],
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    let step_x = adaptive_grid_step(spacing[0], scale, 10.0);
    let step_y = adaptive_grid_step(spacing[1], scale, 10.0);
    if step_x <= 0.0 || step_y <= 0.0 {
        return buf;
    }
    let dot = (1.5 * scale.sqrt()).clamp(1.25, 2.5);
    let half = dot * 0.5;
    let start_x = origin_screen[0].rem_euclid(step_x);
    let start_y = origin_screen[1].rem_euclid(step_y);
    let cols = ((vw - start_x) / step_x).ceil().max(0.0) as usize + 1;
    let rows = ((vh - start_y) / step_y).ceil().max(0.0) as usize + 1;
    if cols.saturating_mul(rows) > 12_000 {
        return buf;
    }
    for r in 0..rows {
        let y = start_y + r as f32 * step_y;
        if y > vh + dot {
            break;
        }
        for c in 0..cols {
            let x = start_x + c as f32 * step_x;
            if x > vw + dot {
                break;
            }
            buf = buf.rounded_rect([x - half, y - half, dot, dot], half, color);
        }
    }
    buf
}

fn paint_lines_grid(
    mut buf: Shape,
    spacing: [f32; 2],
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    let step_x = adaptive_grid_step(spacing[0], scale, 12.0);
    let step_y = adaptive_grid_step(spacing[1], scale, 12.0);
    if step_x > 0.0 {
        let start_x = origin_screen[0].rem_euclid(step_x);
        let cols = ((vw - start_x) / step_x).ceil().max(0.0) as usize + 1;
        for c in 0..cols.min(512) {
            let x = start_x + c as f32 * step_x;
            if x > vw + 1.0 {
                break;
            }
            buf = buf.line([x, 0.0], [x, vh], 1.0, LineCap::Butt, color);
        }
    }
    if step_y > 0.0 {
        let start_y = origin_screen[1].rem_euclid(step_y);
        let rows = ((vh - start_y) / step_y).ceil().max(0.0) as usize + 1;
        for r in 0..rows.min(512) {
            let y = start_y + r as f32 * step_y;
            if y > vh + 1.0 {
                break;
            }
            buf = buf.line([0.0, y], [vw, y], 1.0, LineCap::Butt, color);
        }
    }
    buf
}

fn adaptive_grid_step(spacing: f32, scale: f32, min_screen_px: f32) -> f32 {
    if !spacing.is_finite() || spacing <= 0.0 {
        return 0.0;
    }
    let mut step = spacing * scale;
    let mut guard = 0;
    while step < min_screen_px && guard < 8 {
        step *= 2.0;
        guard += 1;
    }
    step
}

/// Resolved endpoint anchors (and optional custom world-space path) for rendering an edge.
pub(crate) struct ResolvedEdge<'a> {
    pub edge: &'a GraphEdge,
    pub from_world: [f32; 2],
    pub from_side: PortSide,
    pub to_world: [f32; 2],
    pub to_side: PortSide,
    pub custom_path: Option<Path>,
    pub selected: bool,
    pub hovered: bool,
}

/// Builds all visible committed edges in viewport space into `buf`.
pub(crate) fn build_edges_shape<'a>(
    mut buf: Shape,
    edges: &[ResolvedEdge<'a>],
    visible_world: [f32; 4],
    scale: f32,
    world_to_screen: impl Fn([f32; 2]) -> [f32; 2],
    theme: NodeGraphTheme,
) -> Shape {
    let base_width = (1.75 * scale).clamp(1.25, 4.0);
    // Paint resting edges first, then hovered, then selected so highlights read cleanly.
    for pass in 0..3u8 {
        for item in edges {
            let bucket = if item.selected {
                2
            } else if item.hovered {
                1
            } else {
                0
            };
            if bucket != pass {
                continue;
            }
            let (color, width) = if item.selected {
                (theme.edge_selected, base_width + 1.0)
            } else if item.hovered {
                (theme.edge_hover, base_width + 0.6)
            } else {
                let c = item.edge.color.unwrap_or_else(|| theme.tone(item.edge.tone));
                (c, base_width)
            };
            if let Some(custom) = &item.custom_path {
                let Some(raw) = custom.bounds() else {
                    continue;
                };
                let bounds = [raw[0] - 24.0, raw[1] - 24.0, raw[2] + 48.0, raw[3] + 48.0];
                if !rects_intersect(bounds, visible_world) {
                    continue;
                }
                let projected: Vec<(Vec<[f32; 2]>, bool)> = extract_path_subpaths(custom)
                    .into_iter()
                    .map(|(pts, closed)| (pts.into_iter().map(&world_to_screen).collect(), closed))
                    .collect();
                if item.selected {
                    for (pts, closed) in &projected {
                        buf = buf.stroke_with(
                            pts.clone(),
                            *closed,
                            width + 3.0,
                            LineCap::Round,
                            color.alpha(0.22),
                        );
                    }
                }
                for (pts, closed) in projected {
                    buf = buf.stroke_with(pts, closed, width, LineCap::Round, color);
                }
            } else {
                let bounds = edge_bounds(
                    item.edge.style,
                    item.from_world,
                    item.from_side,
                    item.to_world,
                    item.to_side,
                    24.0,
                );
                if !rects_intersect(bounds, visible_world) {
                    continue;
                }
                let path = projected_edge_path(
                    item.edge.style,
                    item.from_world,
                    item.from_side,
                    item.to_world,
                    item.to_side,
                    &world_to_screen,
                );
                if item.selected {
                    buf = buf.stroke_path(&path, width + 3.0, LineCap::Round, color.alpha(0.22));
                }
                buf = buf.stroke_path(&path, width, LineCap::Round, color);
            }
        }
    }
    buf
}

/// Transient interactive overlay data painted above nodes (draft connection wire or marquee box).
pub(crate) enum OverlayPreview {
    None,
    DraftWire {
        from_world: [f32; 2],
        from_side: PortSide,
        to_world: [f32; 2],
        to_side: PortSide,
        valid: bool,
        snapped: bool,
    },
    Marquee {
        world_rect: [f32; 4],
    },
    DropTarget {
        world_rect: [f32; 4],
    },
}

/// Builds the transient overlay vector layer in viewport space into `buf`.
pub(crate) fn build_overlay_shape(
    mut buf: Shape,
    preview: OverlayPreview,
    scale: f32,
    world_to_screen: impl Fn([f32; 2]) -> [f32; 2],
    theme: NodeGraphTheme,
) -> Shape {
    match preview {
        OverlayPreview::None => buf,
        OverlayPreview::DraftWire {
            from_world,
            from_side,
            to_world,
            to_side,
            valid,
            snapped,
        } => {
            let color = if snapped {
                if valid { theme.success } else { theme.danger }
            } else {
                theme.accent
            };
            let width = (2.0 * scale).clamp(1.5, 4.0);
            let path = projected_edge_path(
                EdgeStyle::Bezier,
                from_world,
                from_side,
                to_world,
                to_side,
                &world_to_screen,
            );
            let to_s = world_to_screen(to_world);
            buf = buf.stroke_path(&path, width + 3.0, LineCap::Round, color.alpha(0.22));
            buf = buf.stroke_path(&path, width, LineCap::Round, color);
            let r = ((DEFAULT_PORT_RADIUS + if snapped { 3.5 } else { 1.0 }) * scale)
                .clamp(4.0, 12.0);
            buf = buf.rounded_rect(
                [to_s[0] - r, to_s[1] - r, r * 2.0, r * 2.0],
                r,
                color.alpha(0.35),
            );
            let inner = (r * 0.55).max(2.0);
            buf.rounded_rect(
                [to_s[0] - inner, to_s[1] - inner, inner * 2.0, inner * 2.0],
                inner,
                color,
            )
        }
        OverlayPreview::Marquee { world_rect } => {
            let tl = world_to_screen([world_rect[0], world_rect[1]]);
            let br = world_to_screen([
                world_rect[0] + world_rect[2],
                world_rect[1] + world_rect[3],
            ]);
            let rect = normalize_rect(tl, br);
            if rect[2] < 0.5 && rect[3] < 0.5 {
                return buf;
            }
            buf = buf.rounded_rect(rect, 3.0, theme.marquee_fill);
            let [x, y, w, h] = rect;
            buf.stroke_with(
                vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
                true,
                1.25,
                LineCap::Butt,
                theme.marquee_border,
            )
        }
        OverlayPreview::DropTarget { world_rect } => {
            let tl = world_to_screen([world_rect[0], world_rect[1]]);
            let br = world_to_screen([
                world_rect[0] + world_rect[2],
                world_rect[1] + world_rect[3],
            ]);
            let rect = normalize_rect(tl, br);
            if rect[2] < 0.5 && rect[3] < 0.5 {
                return buf;
            }
            buf = buf.rounded_rect(rect, 6.0, theme.marquee_fill);
            let [x, y, w, h] = rect;
            buf.stroke_with(
                vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
                true,
                2.0,
                LineCap::Round,
                theme.marquee_border,
            )
        }
    }
}
