//! Inline SVG serialization for exported [`crate::Shape`] visuals.

use super::{write_color, write_num, write_u64};
use crate::color::Color;
use crate::shape::{FillRule, Gradient, GradientKind, LineCap, LineJoin, Op, StrokeStyle};

#[derive(Clone, Copy)]
enum SvgPaint {
    Color(Color),
    Grad(usize),
}

fn write_paint(out: &mut String, paint: SvgPaint) {
    match paint {
        SvgPaint::Color(c) => write_color(out, c),
        SvgPaint::Grad(id) => {
            out.push_str("url(#sg");
            write_u64(out, id as u64);
            out.push(')');
        }
    }
}

fn push_contour(d: &mut String, pts: &[[f32; 2]]) {
    d.push('M');
    for (k, p) in pts.iter().enumerate() {
        if k > 0 {
            d.push('L');
        }
        write_num(d, p[0]);
        d.push(',');
        write_num(d, p[1]);
    }
    d.push('Z');
}

fn write_points(out: &mut String, pts: &[[f32; 2]]) {
    for (k, p) in pts.iter().enumerate() {
        if k > 0 {
            out.push(' ');
        }
        write_num(out, p[0]);
        out.push(',');
        write_num(out, p[1]);
    }
}

fn pts_bounds(pts: &[[f32; 2]]) -> [f32; 4] {
    pts.iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |b, p| {
            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
        })
}

fn push_path(body: &mut String, paint: SvgPaint, d: &str, even_odd: bool, anti_alias: bool) {
    if d.is_empty() {
        return;
    }
    body.push_str("<path fill=\"");
    write_paint(body, paint);
    body.push('"');
    if even_odd {
        body.push_str(" fill-rule=\"evenodd\"");
    }
    if !anti_alias {
        body.push_str(" shape-rendering=\"crispEdges\"");
    }
    body.push_str(" d=\"");
    body.push_str(d);
    body.push_str("\"/>");
}

fn push_stroke(
    body: &mut String,
    pts: &[[f32; 2]],
    closed: bool,
    width: f32,
    cap: LineCap,
    style: Option<&StrokeStyle>,
    c: Color,
) {
    let el = if closed { "polygon" } else { "polyline" };
    let cap_str = match cap {
        LineCap::Butt => "butt",
        LineCap::Round => "round",
        LineCap::Square => "square",
    };
    let join = match style.map_or(LineJoin::Round, StrokeStyle::join) {
        LineJoin::Miter => "miter",
        LineJoin::Round => "round",
        LineJoin::Bevel => "bevel",
    };
    body.push('<');
    body.push_str(el);
    body.push_str(" fill=\"none\" stroke=\"");
    write_color(body, c);
    body.push_str("\" stroke-width=\"");
    write_num(body, width);
    body.push_str("\" stroke-linecap=\"");
    body.push_str(cap_str);
    body.push_str("\" stroke-linejoin=\"");
    body.push_str(join);
    body.push('"');
    if let Some(st) = style {
        if st.join() == LineJoin::Miter {
            body.push_str(" stroke-miterlimit=\"");
            write_num(body, st.miter_limit());
            body.push('"');
        }
        if st.is_dashed() {
            body.push_str(" stroke-dasharray=\"");
            for (idx, &d) in st.dash_array().iter().enumerate() {
                if idx > 0 {
                    body.push(' ');
                }
                write_num(body, d);
            }
            body.push('"');
            if st.dash_offset() != 0.0 {
                body.push_str(" stroke-dashoffset=\"");
                write_num(body, st.dash_offset());
                body.push('"');
            }
        }
    }
    body.push_str(" vector-effect=\"non-scaling-stroke\" points=\"");
    write_points(body, pts);
    body.push_str("\"/>");
}

fn write_stops(defs: &mut String, stops: &[(f32, Color)]) {
    for &(t, c) in stops {
        defs.push_str("<stop offset=\"");
        write_num(defs, t * 100.0);
        defs.push_str("%\" stop-color=\"");
        write_color(defs, c);
        defs.push_str("\"/>");
    }
}

/// A shape as inline SVG: fills as paths, strokes as polylines, stretched like Rune's.
#[doc(hidden)] pub fn svg(shape: &crate::Shape, size: (f32, f32)) -> String {
    let [w, h] = shape.view_box.unwrap_or([size.0, size.1]);
    let mut out = String::with_capacity(128);
    out.push_str("<svg viewBox=\"0 0 ");
    write_num(&mut out, w);
    out.push(' ');
    write_num(&mut out, h);
    out.push_str("\" preserveAspectRatio=\"none\" width=\"100%\" height=\"100%\" aria-hidden=\"true\" focusable=\"false\">");
    let mut defs = String::new();
    let mut grad_id = 0usize;
    let mut add_grad = |g: &Gradient, bounds: [f32; 4]| -> SvgPaint {
        let id = grad_id;
        grad_id += 1;
        match g.kind() {
            GradientKind::Linear { start, end } => {
                write_linear_grad(&mut defs, id, [start[0], start[1], end[0], end[1]], g.stops());
            }
            GradientKind::LinearAngle { angle } => {
                let (bw, bh) = ((bounds[2] - bounds[0]).max(0.0), (bounds[3] - bounds[1]).max(0.0));
                let (cx, cy) = ((bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5);
                let (sin, cos) = angle.sin_cos();
                let (dx, dy) = (sin, -cos);
                let half = (dx.abs() * bw + dy.abs() * bh) * 0.5;
                write_linear_grad(
                    &mut defs,
                    id,
                    [cx - dx * half, cy - dy * half, cx + dx * half, cy + dy * half],
                    g.stops(),
                );
            }
            GradientKind::Radial { center: [cx, cy], radius: [rx, ry], rotation } => {
                let r = rx.max(ry).max(1e-3);
                defs.push_str("<radialGradient id=\"sg");
                write_u64(&mut defs, id as u64);
                defs.push_str("\" gradientUnits=\"userSpaceOnUse\" cx=\"");
                write_num(&mut defs, cx);
                defs.push_str("\" cy=\"");
                write_num(&mut defs, cy);
                defs.push_str("\" r=\"");
                write_num(&mut defs, r);
                defs.push('"');
                if let Some([fx, fy]) = g.focal() {
                    defs.push_str(" fx=\"");
                    write_num(&mut defs, fx);
                    defs.push_str("\" fy=\"");
                    write_num(&mut defs, fy);
                    defs.push('"');
                }
                if rotation.abs() > 1e-6 || (rx - ry).abs() > 1e-4 {
                    defs.push_str(" gradientTransform=\"translate(");
                    write_num(&mut defs, cx);
                    defs.push(' ');
                    write_num(&mut defs, cy);
                    defs.push_str(") rotate(");
                    write_num(&mut defs, rotation.to_degrees());
                    defs.push_str(") scale(");
                    write_num(&mut defs, rx / r);
                    defs.push(' ');
                    write_num(&mut defs, ry / r);
                    defs.push_str(") translate(");
                    write_num(&mut defs, -cx);
                    defs.push(' ');
                    write_num(&mut defs, -cy);
                    defs.push_str(")\"");
                }
                defs.push('>');
                write_stops(&mut defs, g.stops());
                defs.push_str("</radialGradient>");
            }
        }
        SvgPaint::Grad(id)
    };
    let mut body = String::new();
    // Consecutive fills of one colour and edge rendering mode share a path.
    let mut fill: Option<(Color, bool)> = None;
    let mut fill_buf = String::new();
    let mut path_buf = String::new();
    let flush = |body: &mut String, fill: &mut Option<(Color, bool)>, fill_buf: &mut String| {
        if let Some((c, aa)) = fill.take() {
            push_path(body, SvgPaint::Color(c), fill_buf, false, aa);
            fill_buf.clear();
        }
    };
    let push_fill = |body: &mut String, fill: &mut Option<(Color, bool)>, fill_buf: &mut String, c: Color, aa: bool, pts: &[[f32; 2]]| {
        if fill.is_some_and(|(fc, faa)| fc != c || faa != aa) {
            flush(body, fill, fill_buf);
        }
        *fill = Some((c, aa));
        push_contour(fill_buf, pts);
    };
    let mut open_groups = 0usize;
    for op in &shape.ops {
        match op {
            Op::Fill { points: pts, color: c, anti_alias: aa } => push_fill(&mut body, &mut fill, &mut fill_buf, *c, *aa, pts),
            Op::Tris(tris) => {
                let (pts, colors) = (&tris.points, &tris.colors);
                if colors.is_empty() {
                    continue;
                }
                for (i, tri) in pts.as_chunks::<3>().0.iter().enumerate() {
                    if tri.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                        continue;
                    }
                    push_fill(&mut body, &mut fill, &mut fill_buf, colors[i.min(colors.len() - 1)], true, tri);
                }
            }
            Op::FillCompound { .. } | Op::FillArea { .. } => {
                let (contours, rule, c, aa) = match op {
                    Op::FillCompound { contours, rule, color, anti_alias } => (contours.as_slice(), *rule, *color, *anti_alias),
                    Op::FillArea { area, color, anti_alias } => (area.contours(), area.rule(), *color, *anti_alias),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill, &mut fill_buf);
                path_buf.clear();
                for pts in contours {
                    push_contour(&mut path_buf, pts);
                }
                push_path(&mut body, SvgPaint::Color(c), &path_buf, rule == FillRule::EvenOdd, aa);
            }
            Op::FillDiagram { spec, offset, color: c, .. } => {
                flush(&mut body, &mut fill, &mut fill_buf);
                path_buf.clear();
                spec.write_svg_path_data(&mut path_buf, *offset);
                push_path(&mut body, SvgPaint::Color(*c), &path_buf, spec.fill_rule() == FillRule::EvenOdd, spec.anti_alias());
            }
            Op::Stroke { points: pts, closed, width, cap, color: c } => {
                flush(&mut body, &mut fill, &mut fill_buf);
                push_stroke(&mut body, pts, *closed, *width, *cap, None, *c);
            }
            Op::Segment { a, b, width, cap, color: c } => {
                flush(&mut body, &mut fill, &mut fill_buf);
                push_stroke(&mut body, &[*a, *b], false, *width, *cap, None, *c);
            }
            Op::Hidden => {}
            Op::FillLayer { .. } | Op::Image(..) | Op::PushClipRect(_) | Op::PopClipRect => {}
            Op::BeginGroup { opacity } | Op::BeginLayer { opacity, .. } => {
                flush(&mut body, &mut fill, &mut fill_buf);
                body.push_str("<g opacity=\"");
                let o = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
                write_num(&mut body, o);
                body.push_str("\">");
                open_groups += 1;
            }
            Op::EndGroup => {
                flush(&mut body, &mut fill, &mut fill_buf);
                if open_groups > 0 {
                    body.push_str("</g>");
                    open_groups -= 1;
                }
            }
            Op::StrokeStyled(styled) => {
                flush(&mut body, &mut fill, &mut fill_buf);
                push_stroke(&mut body, &styled.points, styled.closed, styled.width, styled.style.cap(), Some(&styled.style), styled.color);
            }
            Op::Rect { rect, radius, color: c } => {
                flush(&mut body, &mut fill, &mut fill_buf);
                write_svg_rect(&mut body, *rect, [*radius; 4], SvgPaint::Color(*c));
            }
            Op::RectCorners(rc) => {
                flush(&mut body, &mut fill, &mut fill_buf);
                write_svg_rect(&mut body, rc.rect, rc.radii, SvgPaint::Color(rc.color));
            }
            Op::FillGradient { points: pts, gradient: g } => {
                let g = shape.gradient(*g);
                flush(&mut body, &mut fill, &mut fill_buf);
                if pts.len() >= 3 && !g.is_empty() {
                    let paint = add_grad(g, pts_bounds(pts));
                    path_buf.clear();
                    push_contour(&mut path_buf, pts);
                    push_path(&mut body, paint, &path_buf, false, true);
                }
            }
            Op::FillCompoundGradient { .. } | Op::FillAreaGradient { .. } => {
                let (contours, rule, g) = match op {
                    Op::FillCompoundGradient { contours, rule, gradient } => (contours.as_slice(), *rule, shape.gradient(*gradient)),
                    Op::FillAreaGradient { area, gradient } => (area.contours(), area.rule(), shape.gradient(*gradient)),
                    _ => unreachable!(),
                };
                flush(&mut body, &mut fill, &mut fill_buf);
                path_buf.clear();
                let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
                for pts in contours {
                    push_contour(&mut path_buf, pts);
                    let cb = pts_bounds(pts);
                    b = [b[0].min(cb[0]), b[1].min(cb[1]), b[2].max(cb[2]), b[3].max(cb[3])];
                }
                if !path_buf.is_empty() && !g.is_empty() {
                    let paint = add_grad(g, b);
                    push_path(&mut body, paint, &path_buf, rule == FillRule::EvenOdd, true);
                }
            }
            Op::RectGradient { rect: [rx, ry, rw, rh], radii, gradient: g } => {
                let g = shape.gradient(*g);
                flush(&mut body, &mut fill, &mut fill_buf);
                if !g.is_empty() {
                    let paint = add_grad(g, [*rx, *ry, *rx + *rw, *ry + *rh]);
                    write_svg_rect(&mut body, [*rx, *ry, *rw, *rh], *radii, paint);
                }
            }
        }
    }
    flush(&mut body, &mut fill, &mut fill_buf);
    for _ in 0..open_groups {
        body.push_str("</g>");
    }
    if !defs.is_empty() {
        out.push_str("<defs>");
        out.push_str(&defs);
        out.push_str("</defs>");
    }
    out.push_str(&body);
    out.push_str("</svg>");
    out
}

fn write_linear_grad(defs: &mut String, id: usize, [x1, y1, x2, y2]: [f32; 4], stops: &[(f32, Color)]) {
    defs.push_str("<linearGradient id=\"sg");
    write_u64(defs, id as u64);
    defs.push_str("\" gradientUnits=\"userSpaceOnUse\" x1=\"");
    write_num(defs, x1);
    defs.push_str("\" y1=\"");
    write_num(defs, y1);
    defs.push_str("\" x2=\"");
    write_num(defs, x2);
    defs.push_str("\" y2=\"");
    write_num(defs, y2);
    defs.push_str("\">");
    write_stops(defs, stops);
    defs.push_str("</linearGradient>");
}

fn write_svg_rect(out: &mut String, [rx, ry, rw, rh]: [f32; 4], radii: [f32; 4], fill: SvgPaint) {
    let [mut tl, mut tr, mut br, mut bl] = radii.map(|r| r.max(0.0));
    let mut f = 1.0f32;
    for (sum, lim) in [(tl + tr, rw), (bl + br, rw), (tl + bl, rh), (tr + br, rh)] {
        if sum > lim {
            f = f.min(lim / sum);
        }
    }
    [tl, tr, br, bl] = [tl * f, tr * f, br * f, bl * f];
    if tl == tr && tr == br && br == bl {
        out.push_str("<rect x=\"");
        write_num(out, rx);
        out.push_str("\" y=\"");
        write_num(out, ry);
        out.push_str("\" width=\"");
        write_num(out, rw);
        out.push_str("\" height=\"");
        write_num(out, rh);
        out.push('"');
        if tl != 0.0 {
            out.push_str(" rx=\"");
            write_num(out, tl);
            out.push_str("\" ry=\"");
            write_num(out, tl);
            out.push('"');
        }
        out.push_str(" fill=\"");
        write_paint(out, fill);
        out.push_str("\"/>");
    } else {
        let (x0, y0, x1, y1) = (rx, ry, rx + rw, ry + rh);
        out.push_str("<path fill=\"");
        write_paint(out, fill);
        out.push_str("\" d=\"M");
        write_num(out, x0 + tl);
        out.push(',');
        write_num(out, y0);
        out.push_str(" H");
        write_num(out, x1 - tr);
        out.push_str(" A");
        write_num(out, tr);
        out.push(',');
        write_num(out, tr);
        out.push_str(",0,0,1,");
        write_num(out, x1);
        out.push(',');
        write_num(out, y0 + tr);
        out.push_str(" V");
        write_num(out, y1 - br);
        out.push_str(" A");
        write_num(out, br);
        out.push(',');
        write_num(out, br);
        out.push_str(",0,0,1,");
        write_num(out, x1 - br);
        out.push(',');
        write_num(out, y1);
        out.push_str(" H");
        write_num(out, x0 + bl);
        out.push_str(" A");
        write_num(out, bl);
        out.push(',');
        write_num(out, bl);
        out.push_str(",0,0,1,");
        write_num(out, x0);
        out.push(',');
        write_num(out, y1 - bl);
        out.push_str(" V");
        write_num(out, y0 + tl);
        out.push_str(" A");
        write_num(out, tl);
        out.push(',');
        write_num(out, tl);
        out.push_str(",0,0,1,");
        write_num(out, x0 + tl);
        out.push(',');
        write_num(out, y0);
        out.push_str(" Z\"/>");
    }
}
