//! Exact Bézier and closed-polygon [`DiagramPathSpec`] builders for Mermaid node solid fills.
//!
//! Each builder anchors geometry at a canonical local origin (`[0.0, 0.0]`) and returns
//! `(origin_in_diagram, spec)`. Same-sized nodes anywhere in a diagram therefore produce identical
//! [`rune::shape::DiagramPathKey`] values and share one compiled outline record regardless of
//! position or fill colour.

use crate::compat::shape::{DiagramPathSpec, PathCommand};

use super::shape::{GLYPH, NodeShape, STACK, rim};

/// Optimal cubic Bézier handle ratio for a 90° elliptical arc (`4 * (sqrt(2) - 1) / 3`).
const KAPPA: f32 = 0.552_284_8;

/// An axis-aligned ellipse centered at `ctr` with radii `(rx, ry)`, anchored at `[0.0, 0.0]`.
pub(crate) fn ellipse(ctr: [f32; 2], rx: f32, ry: f32) -> ([f32; 2], DiagramPathSpec) {
    (ctr, DiagramPathSpec::ellipse([0.0, 0.0], rx, ry))
}

/// An axis-aligned rounded rectangle starting at `origin` with size `(w, h)` and corner radius `r`.
pub(crate) fn rounded_rect(origin: [f32; 2], w: f32, h: f32, r: f32) -> ([f32; 2], DiagramPathSpec) {
    let r = if r.is_finite() {
        r.min(w * 0.5).min(h * 0.5).max(0.0)
    } else {
        0.0
    };
    let r = if r < 0.5 { 0.0 } else { r };
    (origin, DiagramPathSpec::rounded_rect([0.0, 0.0, w, h], r))
}

fn polygon(origin: [f32; 2], pts: &[[f32; 2]]) -> ([f32; 2], DiagramPathSpec) {
    (origin, DiagramPathSpec::polygon(pts))
}

/// Vertical cylinder silhouette `[0..w, 0..h]` with semi-elliptical top and bottom rims of height
/// `ry` (exact 4-cubic rim caps + vertical sides).
pub(crate) fn cylinder_body(origin: [f32; 2], w: f32, h: f32, ry: f32) -> Option<([f32; 2], DiagramPathSpec)> {
    if !(w > 0.0 && h > 0.0 && ry >= 0.0 && w.is_finite() && h.is_finite() && ry.is_finite()) {
        return None;
    }
    let rx = w * 0.5;
    let ry = ry.min(h * 0.5);
    if ry < 1.0e-3 {
        return Some(rounded_rect(origin, w, h, 0.0));
    }
    let (cx, kx, ky) = (rx, rx * KAPPA, ry * KAPPA);
    let has_side = (h - 2.0 * ry) > 1.0e-4;
    let mut cmds = Vec::with_capacity(8);
    cmds.push(PathCommand::MoveTo([0.0, ry]));
    cmds.push(PathCommand::CubicTo([0.0, ry - ky], [cx - kx, 0.0], [cx, 0.0]));
    cmds.push(PathCommand::CubicTo([cx + kx, 0.0], [w, ry - ky], [w, ry]));
    if has_side {
        cmds.push(PathCommand::LineTo([w, h - ry]));
    }
    cmds.push(PathCommand::CubicTo([w, h - ry + ky], [cx + kx, h], [cx, h]));
    cmds.push(PathCommand::CubicTo([cx - kx, h], [0.0, h - ry + ky], [0.0, h - ry]));
    cmds.push(PathCommand::Close);
    Some((origin, DiagramPathSpec::new(cmds)))
}

/// Horizontal cylinder silhouette `[0..w, 0..h]` with semi-elliptical end caps of width `rx`.
pub(crate) fn hcylinder_body(origin: [f32; 2], w: f32, h: f32, rx: f32) -> Option<([f32; 2], DiagramPathSpec)> {
    if !(w > 0.0 && h > 0.0 && rx >= 0.0 && w.is_finite() && h.is_finite() && rx.is_finite()) {
        return None;
    }
    let rx = rx.min(w * 0.5);
    let ry = h * 0.5;
    if rx < 1.0e-3 {
        return Some(rounded_rect(origin, w, h, 0.0));
    }
    let (cy, kx, ky) = (ry, rx * KAPPA, ry * KAPPA);
    let has_body = (w - 2.0 * rx) > 1.0e-4;
    let mut cmds = Vec::with_capacity(8);
    cmds.push(PathCommand::MoveTo([w - rx, 0.0]));
    cmds.push(PathCommand::CubicTo([w - rx + kx, 0.0], [w, cy - ky], [w, cy]));
    cmds.push(PathCommand::CubicTo([w, cy + ky], [w - rx + kx, h], [w - rx, h]));
    if has_body {
        cmds.push(PathCommand::LineTo([rx, h]));
    }
    cmds.push(PathCommand::CubicTo([rx - kx, h], [0.0, cy + ky], [0.0, cy]));
    cmds.push(PathCommand::CubicTo([0.0, cy - ky], [rx - kx, 0.0], [rx, 0.0]));
    cmds.push(PathCommand::Close);
    Some((origin, DiagramPathSpec::new(cmds)))
}

/// Half-rounded delay gate (`NodeShape::Delay`): square left edge, semicircular right cap.
fn delay(origin: [f32; 2], w: f32, h: f32) -> Option<([f32; 2], DiagramPathSpec)> {
    let r = h * 0.5;
    if !(w > r && h > 0.0) {
        return None;
    }
    let (cy, k) = (r, r * KAPPA);
    Some((
        origin,
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([0.0, 0.0]),
            PathCommand::LineTo([w - r, 0.0]),
            PathCommand::CubicTo([w - r + k, 0.0], [w, cy - k], [w, cy]),
            PathCommand::CubicTo([w, cy + k], [w - r + k, h], [w - r, h]),
            PathCommand::LineTo([0.0, h]),
            PathCommand::Close,
        ]),
    ))
}

/// Display / curved-trapezoid node: semicircular right cap and two exact quadratic left curves.
fn curved_trapezoid(origin: [f32; 2], w: f32, h: f32) -> Option<([f32; 2], DiagramPathSpec)> {
    let (r, inset, cy) = (h * 0.5, h * 0.25, h * 0.5);
    if !(w > r + inset && h > 0.0) {
        return None;
    }
    let k = r * KAPPA;
    Some((
        origin,
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([inset, 0.0]),
            PathCommand::LineTo([w - r, 0.0]),
            PathCommand::CubicTo([w - r + k, 0.0], [w, cy - k], [w, cy]),
            PathCommand::CubicTo([w, cy + k], [w - r + k, h], [w - r, h]),
            PathCommand::LineTo([inset, h]),
            PathCommand::QuadTo([0.0, h], [0.0, cy]),
            PathCommand::QuadTo([0.0, 0.0], [inset, 0.0]),
            PathCommand::Close,
        ]),
    ))
}

/// Stored-data bow rectangle: concave semi-elliptical right side, convex left side.
fn bow_rect(origin: [f32; 2], w: f32, h: f32) -> Option<([f32; 2], DiagramPathSpec)> {
    let (rx, ry, cy) = (h * 0.25, h * 0.5, h * 0.5);
    if !(w > 2.0 * rx + 1.0e-2 && h > 0.0) {
        return None;
    }
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    Some((
        origin,
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([w, 0.0]),
            PathCommand::CubicTo([w - kx, 0.0], [w - rx, cy - ky], [w - rx, cy]),
            PathCommand::CubicTo([w - rx, cy + ky], [w - kx, h], [w, h]),
            PathCommand::LineTo([rx, h]),
            PathCommand::CubicTo([rx - kx, h], [0.0, cy + ky], [0.0, cy]),
            PathCommand::CubicTo([0.0, cy - ky], [rx - kx, 0.0], [rx, 0.0]),
            PathCommand::Close,
        ]),
    ))
}

/// Preserved analytic fill curve for `shape` centered at `ctr` with box `size`, or `None` when
/// the shape stays on the sampled triangulated polyline path (unfilled text/braces, sampled
/// sine-wave documents/flags, radial clouds/bangs, or self-touching hourglasses).
#[cfg(test)]
pub(crate) fn node_fill(
    shape: NodeShape,
    ctr: [f32; 2],
    size: [f32; 2],
) -> Option<([f32; 2], DiagramPathSpec)> {
    node_fill_with_radius(shape, ctr, size, super::shape::RECT_RADIUS)
}

pub(crate) fn node_fill_with_radius(
    shape: NodeShape,
    ctr: [f32; 2],
    size: [f32; 2],
    rect_radius: f32,
) -> Option<([f32; 2], DiagramPathSpec)> {
    use NodeShape as S;
    let [w, h] = size;
    if !(w > 0.0 && h > 0.0 && ctr[0].is_finite() && ctr[1].is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    let origin = [ctr[0] - w * 0.5, ctr[1] - h * 0.5];
    match shape {
        S::Rect => Some(rounded_rect(origin, w, h, rect_radius)),
        S::Subroutine | S::DividedRect | S::LinedRect | S::WindowPane | S::TaggedRect => {
            Some(rounded_rect(origin, w, h, super::shape::RECT_RADIUS))
        }
        S::Round => Some(rounded_rect(origin, w, h, 10.0)),
        S::Stadium => Some(rounded_rect(origin, w, h, h * 0.5)),
        S::Fork => Some(rounded_rect(origin, w, h, 2.0)),
        S::Circle
        | S::DoubleCircle
        | S::SmallCircle
        | S::FilledCircle
        | S::FramedCircle
        | S::CrossedCircle => Some(ellipse(ctr, w * 0.5, h * 0.5)),
        S::Cylinder | S::LinedCylinder => cylinder_body(origin, w, h, rim(w)),
        S::HCylinder => hcylinder_body(origin, w, h, 8.0),
        S::Delay => delay(origin, w, h),
        S::CurvedTrapezoid => curved_trapezoid(origin, w, h),
        S::BowRect => bow_rect(origin, w, h),
        S::Diamond => Some(polygon(origin, &[[w * 0.5, 0.0], [w, h * 0.5], [w * 0.5, h], [0.0, h * 0.5]])),
        S::Hexagon => {
            let i = h * 0.25;
            (w > 2.0 * i).then(|| polygon(origin, &[[i, 0.0], [w - i, 0.0], [w, h * 0.5], [w - i, h], [i, h], [0.0, h * 0.5]]))
        }
        S::Asymmetric => {
            let i = h / 3.0;
            (w > i).then(|| polygon(origin, &[[0.0, 0.0], [w, 0.0], [w, h], [0.0, h], [i, h * 0.5]]))
        }
        S::LeanRight => {
            let s = h * 0.3;
            (w > s).then(|| polygon(origin, &[[s, 0.0], [w, 0.0], [w - s, h], [0.0, h]]))
        }
        S::LeanLeft => {
            let s = h * 0.3;
            (w > s).then(|| polygon(origin, &[[0.0, 0.0], [w - s, 0.0], [w, h], [s, h]]))
        }
        S::TrapBottom => {
            let s = h * 0.3;
            (w > 2.0 * s).then(|| polygon(origin, &[[s, 0.0], [w - s, 0.0], [w, h], [0.0, h]]))
        }
        S::TrapTop => {
            let s = h * 0.3;
            (w > 2.0 * s).then(|| polygon(origin, &[[0.0, 0.0], [w, 0.0], [w - s, h], [s, h]]))
        }
        S::Card => (w > 12.0 && h > 12.0)
            .then(|| polygon(origin, &[[12.0, 0.0], [w, 0.0], [w, h], [0.0, h], [0.0, 12.0]])),
        S::Note => (w > 10.0 && h > 10.0)
            .then(|| polygon(origin, &[[0.0, 0.0], [w - 10.0, 0.0], [w, 10.0], [w, h], [0.0, h]])),
        S::NotchedPentagon => (w > 24.0 && h > 12.0).then(|| {
            polygon(origin, &[[12.0, 0.0], [w - 12.0, 0.0], [w, 12.0], [w, h], [0.0, h], [0.0, 12.0]])
        }),
        S::SlopedRect => (h > 12.0)
            .then(|| polygon(origin, &[[0.0, 12.0], [w, 0.0], [w, h], [0.0, h]])),
        S::StackedRect => {
            let (fw, fh) = (w - 2.0 * STACK, h - 2.0 * STACK);
            (fw > 0.0 && fh > 0.0).then(|| rounded_rect([origin[0], origin[1] + 2.0 * STACK], fw, fh, 0.0))
        }
        S::Triangle => Some(polygon(origin, &[[w * 0.5, 0.0], [w, h], [0.0, h]])),
        S::FlippedTriangle => Some(polygon(origin, &[[0.0, 0.0], [w, 0.0], [w * 0.5, h]])),
        S::Bolt => {
            let g_origin = [ctr[0] - GLYPH * 0.5, origin[1]];
            let p = |x: f32, y: f32| [x * GLYPH, y * GLYPH];
            Some(polygon(
                g_origin,
                &[p(0.6, 0.0), p(0.15, 0.58), p(0.45, 0.58), p(0.35, 1.0), p(0.85, 0.4), p(0.55, 0.4), p(0.75, 0.0)],
            ))
        }
        S::Bang
        | S::Cloud
        | S::Hourglass
        | S::BraceLeft
        | S::BraceRight
        | S::Braces
        | S::Document
        | S::LinedDocument
        | S::Documents
        | S::TaggedDocument
        | S::Flag
        | S::Text => None,
    }
}

#[cfg(all(test, feature = "ui"))]
#[path = "curves_tests.rs"]
mod tests;
