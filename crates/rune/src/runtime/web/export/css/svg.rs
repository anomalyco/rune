//! Inline SVG serialization for exported [`crate::Shape`] visuals.

use std::fmt::Write;

use super::{color, num};
use crate::color::Color;
use crate::shape::{FillRule, Gradient, GradientKind, LineCap, LineJoin, Op, StrokeStyle};

fn push_contour(d: &mut String, pts: &[[f32; 2]]) {
    d.push('M');
    for (k, p) in pts.iter().enumerate() {
        if k > 0 { d.push('L'); }
        write!(d, "{},{}", num(p[0]), num(p[1])).ok();
    }
    d.push('Z');
}

fn format_points(pts: &[[f32; 2]]) -> String {
    pts.iter().map(|p| format!("{},{}", num(p[0]), num(p[1]))).collect::<Vec<_>>().join(" ")
}

fn pts_bounds(pts: &[[f32; 2]]) -> [f32; 4] {
    pts.iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |b, p| {
            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
        })
}

fn push_path(body: &mut String, paint: &str, d: &str, even_odd: bool, anti_alias: bool) {
    if d.is_empty() { return; }
    let rule = if even_odd { " fill-rule=\"evenodd\"" } else { "" };
    let sr = if anti_alias { "" } else { " shape-rendering=\"crispEdges\"" };
    write!(body, "<path fill=\"{paint}\"{rule}{sr} d=\"{d}\"/>").ok();
}

fn push_stroke(body: &mut String, pts: &[[f32; 2]], closed: bool, width: f32, cap: LineCap, style: Option<&StrokeStyle>, c: Color) {
    let el = if closed { "polygon" } else { "polyline" };
    let cap_str = match cap { LineCap::Butt => "butt", LineCap::Round => "round", LineCap::Square => "square" };
    let join = match style.map_or(LineJoin::Round, StrokeStyle::join) {
        LineJoin::Miter => "miter", LineJoin::Round => "round", LineJoin::Bevel => "bevel",
    };
    write!(body, "<{el} fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{cap_str}\" stroke-linejoin=\"{join}\"",
        color(c), num(width)).ok();
    if let Some(st) = style {
        if st.join() == LineJoin::Miter { write!(body, " stroke-miterlimit=\"{}\"", num(st.miter_limit())).ok(); }
        if st.is_dashed() {
            body.push_str(" stroke-dasharray=\"");
            for (idx, &d) in st.dash_array().iter().enumerate() {
                if idx > 0 { body.push(' '); }
                body.push_str(&num(d));
            }
            body.push('"');
            if st.dash_offset() != 0.0 { write!(body, " stroke-dashoffset=\"{}\"", num(st.dash_offset())).ok(); }
        }
    }
    write!(body, " vector-effect=\"non-scaling-stroke\" points=\"{}\"/>", format_points(pts)).ok();
}

/// A shape as inline SVG: fills as paths, strokes as polylines, stretched like Rune's.
pub(in super::super) fn svg(shape: &crate::Shape, size: (f32, f32)) -> String {
    let [w, h] = shape.view_box.unwrap_or([size.0, size.1]);
    let mut out = format!(
        "<svg viewBox=\"0 0 {} {}\" preserveAspectRatio=\"none\" width=\"100%\" height=\"100%\" aria-hidden=\"true\" focusable=\"false\">",
        num(w), num(h),
    );
    let mut defs = String::new();
    let mut grad_id = 0usize;
    let mut add_grad = |g: &Gradient, bounds: [f32; 4]| -> String {
        let id = format!("sg{grad_id}");
        grad_id += 1;
        let stops: String = g.stops().iter()
            .map(|&(t, c)| format!("<stop offset=\"{}%\" stop-color=\"{}\"/>", num(t * 100.0), color(c)))
            .collect();
        match g.kind() {
            GradientKind::Linear { start, end } => {
                write_linear_grad(&mut defs, &id, [start[0], start[1], end[0], end[1]], &stops);
            }
            GradientKind::LinearAngle { angle } => {
                let (bw, bh) = ((bounds[2] - bounds[0]).max(0.0), (bounds[3] - bounds[1]).max(0.0));
                let (cx, cy) = ((bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5);
                let (sin, cos) = angle.sin_cos();
                let (dx, dy) = (sin, -cos);
                let half = (dx.abs() * bw + dy.abs() * bh) * 0.5;
                write_linear_grad(&mut defs, &id, [cx - dx * half, cy - dy * half, cx + dx * half, cy + dy * half], &stops);
            }
            GradientKind::Radial { center: [cx, cy], radius: [rx, ry], rotation } => {
                let r = rx.max(ry).max(1e-3);
                let mut xf = String::new();
                if rotation.abs() > 1e-6 || (rx - ry).abs() > 1e-4 {
                    write!(xf, " gradientTransform=\"translate({} {}) rotate({}) scale({} {}) translate({} {})\"",
                        num(cx), num(cy), num(rotation.to_degrees()), num(rx / r), num(ry / r), num(-cx), num(-cy)).ok();
                }
                write!(defs, "<radialGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" cx=\"{}\" cy=\"{}\" r=\"{}\"{xf}>{stops}</radialGradient>",
                    num(cx), num(cy), num(r)).ok();
            }
        }
        format!("url(#{id})")
    };
    let mut body = String::new();
    // Consecutive fills of one colour and edge rendering mode share a path.
    let mut fill: Option<(Color, bool, String)> = None;
    let flush = |body: &mut String, fill: &mut Option<(Color, bool, String)>| {
        if let Some((c, aa, d)) = fill.take() { push_path(body, &color(c), &d, false, aa); }
    };
    let push_fill = |body: &mut String, fill: &mut Option<(Color, bool, String)>, c: Color, aa: bool, pts: &[[f32; 2]]| {
        if fill.as_ref().is_some_and(|(fc, faa, _)| *fc != c || *faa != aa) { flush(body, fill); }
        push_contour(&mut fill.get_or_insert_with(|| (c, aa, String::new())).2, pts);
    };
    for op in &shape.ops {
        match op {
            Op::Fill { points: pts, color: c, anti_alias: aa } => push_fill(&mut body, &mut fill, *c, *aa, pts),
            Op::Tris { points: pts, colors } => {
                if colors.is_empty() { continue; }
                for (i, tri) in pts.as_chunks::<3>().0.iter().enumerate() {
                    if tri.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) { continue; }
                    push_fill(&mut body, &mut fill, colors[i.min(colors.len() - 1)], true, tri);
                }
            }
            Op::FillCompound { .. } | Op::FillArea { .. } => {
                let (contours, rule, c, aa) = match op {
                    Op::FillCompound { contours, rule, color, anti_alias } => (contours.as_slice(), *rule, *color, *anti_alias),
                    Op::FillArea { area, color, anti_alias } => (area.contours(), area.rule(), *color, *anti_alias),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill);
                let mut d = String::new();
                for pts in contours { push_contour(&mut d, pts); }
                push_path(&mut body, &color(c), &d, rule == FillRule::EvenOdd, aa);
            }
            Op::FillDiagram { spec, offset, color: c, .. } => {
                flush(&mut body, &mut fill);
                let mut d = String::new();
                spec.write_svg_path_data(&mut d, *offset);
                push_path(&mut body, &color(*c), &d, spec.fill_rule() == FillRule::EvenOdd, spec.anti_alias());
            }
            Op::Stroke { points: pts, closed, width, cap, color: c } => {
                flush(&mut body, &mut fill);
                push_stroke(&mut body, pts, *closed, *width, *cap, None, *c);
            }
            Op::StrokeStyled { points: pts, closed, width, style, color: c } => {
                flush(&mut body, &mut fill);
                push_stroke(&mut body, pts, *closed, *width, style.cap(), Some(style), *c);
            }
            Op::Rect { rect, radii, color: c } => {
                flush(&mut body, &mut fill);
                write_svg_rect(&mut body, *rect, *radii, &color(*c));
            }
            Op::FillGradient { points: pts, gradient: g } => {
                flush(&mut body, &mut fill);
                if pts.len() >= 3 && !g.is_empty() {
                    let paint = add_grad(g, pts_bounds(pts));
                    let mut d = String::new();
                    push_contour(&mut d, pts);
                    push_path(&mut body, &paint, &d, false, true);
                }
            }
            Op::FillCompoundGradient { .. } | Op::FillAreaGradient { .. } => {
                let (contours, rule, g) = match op {
                    Op::FillCompoundGradient { contours, rule, gradient } => (contours.as_slice(), *rule, gradient),
                    Op::FillAreaGradient { area, gradient } => (area.contours(), area.rule(), gradient),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill);
                let mut d = String::new();
                let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
                for pts in contours {
                    push_contour(&mut d, pts);
                    let cb = pts_bounds(pts);
                    b = [b[0].min(cb[0]), b[1].min(cb[1]), b[2].max(cb[2]), b[3].max(cb[3])];
                }
                if !d.is_empty() && !g.is_empty() {
                    let paint = add_grad(g, b);
                    push_path(&mut body, &paint, &d, rule == FillRule::EvenOdd, true);
                }
            }
            Op::RectGradient { rect: [rx, ry, rw, rh], radii, gradient: g } => {
                flush(&mut body, &mut fill);
                if !g.is_empty() {
                    let paint = add_grad(g, [*rx, *ry, *rx + *rw, *ry + *rh]);
                    write_svg_rect(&mut body, [*rx, *ry, *rw, *rh], *radii, &paint);
                }
            }
        }
    }
    flush(&mut body, &mut fill);
    if !defs.is_empty() { write!(out, "<defs>{defs}</defs>").ok(); }
    out.push_str(&body);
    out.push_str("</svg>");
    out
}

fn write_linear_grad(defs: &mut String, id: &str, [x1, y1, x2, y2]: [f32; 4], stops: &str) {
    write!(defs, "<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">{stops}</linearGradient>",
        num(x1), num(y1), num(x2), num(y2)).ok();
}

fn write_svg_rect(out: &mut String, [rx, ry, rw, rh]: [f32; 4], radii: [f32; 4], fill: &str) {
    let [mut tl, mut tr, mut br, mut bl] = radii.map(|r| r.max(0.0));
    let mut f = 1.0f32;
    for (sum, lim) in [(tl + tr, rw), (bl + br, rw), (tl + bl, rh), (tr + br, rh)] {
        if sum > lim { f = f.min(lim / sum); }
    }
    [tl, tr, br, bl] = [tl * f, tr * f, br * f, bl * f];
    if tl == tr && tr == br && br == bl {
        let r_attr = if tl == 0.0 { String::new() } else { format!(" rx=\"{}\" ry=\"{}\"", num(tl), num(tl)) };
        write!(out, "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"{r_attr} fill=\"{fill}\"/>",
            num(rx), num(ry), num(rw), num(rh)).ok();
    } else {
        let (x0, y0, x1, y1) = (rx, ry, rx + rw, ry + rh);
        write!(
            out,
            "<path fill=\"{fill}\" d=\"M{},{} H{} A{},{},0,0,1,{},{} V{} A{},{},0,0,1,{},{} H{} A{},{},0,0,1,{},{} V{} A{},{},0,0,1,{},{} Z\"/>",
            num(x0 + tl), num(y0),
            num(x1 - tr), num(tr), num(tr), num(x1), num(y0 + tr),
            num(y1 - br), num(br), num(br), num(x1 - br), num(y1),
            num(x0 + bl), num(bl), num(bl), num(x0), num(y1 - bl),
            num(y0 + tl), num(tl), num(tl), num(x0 + tl), num(y0),
        ).ok();
    }
}
