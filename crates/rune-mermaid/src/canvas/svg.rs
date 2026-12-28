//! Static, self-contained SVG serialization for a laid-out Mermaid [`Scene`].
//!
//! Emits plain SVG 1.1 geometry (`<rect>`, `<path>`, `<text>`/`<tspan>`) with no scripts,
//! embedded images, external fonts, or `url()` references so the output is safe for rich copy,
//! HTML/DOCX/PDF export, and lightbox save-as-SVG.

use std::borrow::Cow;

use crate::compat::{Align, Color, LineCap, TextStyle};

use super::geometry::QUARTER_ARC;
use super::model::Code;
use super::{CARD_PAD, Op, Scene, TITLE_GAP, measure, title_font};
use crate::DiagramStyle;

#[path = "svg/fmt.rs"]
mod fmt;

use fmt::{
    ColorCache, fmt_alpha_bytes, fmt_num_bytes, push_hundredths, push_xml_escaped_bytes,
    quantize_hundredths, write_hundredths,
};
pub(super) use fmt::push_xml_escaped;
#[cfg(test)]
use fmt::{encode_rgb_hex, fmt_alpha_slow, fmt_num_slow};
#[cfg(test)]
pub(crate) use fmt::{fmt_alpha, fmt_num};

const MONO_SVG_FAMILY: &str = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";
const SANS_SVG_FAMILY_ESCAPED: &str =
    "system-ui, -apple-system, &#39;Segoe UI&#39;, Roboto, Helvetica, Arial, sans-serif";

struct LabelLayout {
    at: [f32; 2],
    size: [f32; 2],
    font: TextStyle,
    color: Color,
    wrap: bool,
    align: Align,
}

/// Serializes `scene` styled by `paint` into a self-contained static SVG document.
///
/// When `framed` is true (the default for `render_svg`, `Drawing::to_svg`, and
/// `DrawingModel::to_svg`), wraps the title and fitted diagram inside the rounded surface card
/// with padding and border. When false, emits only the title and fitted diagram with a tight
/// `viewBox`.
pub(crate) fn render(scene: &Scene, paint: &DiagramStyle, framed: bool) -> String {
    let title_style = title_font(paint);
    let title_m = scene.title.as_deref().map(|t| measure(t, title_style));
    let title_h = title_m.as_ref().map_or(0.0, |t| t.size[1] + TITLE_GAP);
    let content_w = title_m.as_ref().map_or(scene.size[0], |t| scene.size[0].max(t.size[0]));
    let content_h = scene.size[1] + title_h;
    let pad = if framed { CARD_PAD } else { 0.0 };
    let total_w = (content_w + 2.0 * pad).max(1.0);
    let total_h = (content_h + 2.0 * pad).max(1.0);

    // Build into a byte buffer and validate UTF-8 once at the end so numeric formatting skips
    // per-coordinate `str::from_utf8` checks without `unsafe`.
    let mut out = Vec::with_capacity(2048 + scene.ops.len() * 96 + scene.labels.len() * 192);
    let mut colors = ColorCache::default();
    out.extend_from_slice(br#"<svg xmlns="http://www.w3.org/2000/svg" width=""#);
    fmt_num_bytes(&mut out, total_w);
    out.extend_from_slice(br#"" height=""#);
    fmt_num_bytes(&mut out, total_h);
    out.extend_from_slice(br#"" viewBox="0 0 "#);
    fmt_num_bytes(&mut out, total_w);
    out.push(b' ');
    fmt_num_bytes(&mut out, total_h);
    out.extend_from_slice(b"\">\n");

    if framed {
        let bw = 0.5f32;
        out.extend_from_slice(br#"  <rect x="0.25" y="0.25" width=""#);
        fmt_num_bytes(&mut out, (total_w - bw).max(0.0));
        out.extend_from_slice(br#"" height=""#);
        fmt_num_bytes(&mut out, (total_h - bw).max(0.0));
        out.extend_from_slice(br#"" rx="6" ry="6""#);
        push_paint_attr(&mut out, &mut colors, b"fill", paint.surface);
        if paint.surface_border.a > 1e-4 {
            push_paint_attr(&mut out, &mut colors, b"stroke", paint.surface_border);
            out.extend_from_slice(br#" stroke-width="0.5""#);
        }
        out.extend_from_slice(b"/>\n");
    }

    if let Some(t) = &title_m {
        let layout = LabelLayout {
            at: [(total_w - t.size[0]) * 0.5, pad], size: t.size, font: title_style,
            color: paint.text, wrap: t.wrap, align: Align::Center,
        };
        emit_label(&mut out, &mut colors, b"  ", &t.text, &t.code, layout);
    }

    let dx = (total_w - scene.size[0]) * 0.5;
    let dy = pad + title_h;
    let scaled = (scene.scale - 1.0).abs() > 1e-4;
    let shifted = dx.abs() > 1e-3 || dy.abs() > 1e-3;
    out.extend_from_slice(b"  <g");
    if shifted || scaled {
        out.extend_from_slice(br#" transform=""#);
        if shifted {
            out.extend_from_slice(b"translate(");
            fmt_num_bytes(&mut out, dx);
            out.push(b' ');
            fmt_num_bytes(&mut out, dy);
            out.push(b')');
        }
        if scaled {
            if shifted {
                out.push(b' ');
            }
            out.extend_from_slice(b"scale(");
            fmt_num_bytes(&mut out, scene.scale);
            out.push(b')');
        }
        out.push(b'"');
    }
    out.extend_from_slice(b">\n");

    let [ox, oy] = scene.ops_offset;
    let ops = scene.ops.as_slice();
    let mut i = 0;
    while i < ops.len() {
        // `Canvas::shape` emits a fill immediately followed by a closed stroke on the same
        // outline; SVG 1.1 paints fill then stroke with independent `*-opacity`, so one `<path>`
        // renders identically while halving path emission and output size.
        if let Op::Fill(fill_pts, fill_color) = &ops[i]
            && fill_pts.len() >= 3
            && fill_color.a > 1e-4
            && let Some(Op::Stroke { points: stroke_pts, closed: true, width, cap, color, dash }) =
                ops.get(i + 1)
            && width.is_finite()
            && *width > 0.0
            && color.a > 1e-4
            && fill_pts == stroke_pts
        {
            out.extend_from_slice(br#"    <path d=""#);
            push_points(&mut out, fill_pts, true, ox, oy);
            out.push(b'"');
            push_paint_attr(&mut out, &mut colors, b"fill", *fill_color);
            push_stroke_attrs(&mut out, &mut colors, true, *width, *cap, *color, *dash);
            out.extend_from_slice(b"/>\n");
            i += 2;
            continue;
        }
        emit_op(&mut out, &mut colors, &ops[i], ox, oy);
        i += 1;
    }
    for l in &scene.labels {
        let layout = LabelLayout {
            at: l.at, size: l.size, font: l.font, color: l.color, wrap: l.wrap, align: l.align,
        };
        emit_label(&mut out, &mut colors, b"    ", &l.text, &l.code, layout);
    }

    out.extend_from_slice(b"  </g>\n</svg>\n");
    String::from_utf8(out).unwrap_or_default()
}

fn emit_op(out: &mut Vec<u8>, colors: &mut ColorCache, op: &Op, ox: f32, oy: f32) {
    match op {
        Op::Fill(points, color) => {
            if points.len() < 3 || color.a <= 1e-4 {
                return;
            }
            out.extend_from_slice(br#"    <path d=""#);
            push_points(out, points, true, ox, oy);
            out.push(b'"');
            push_paint_attr(out, colors, b"fill", *color);
            out.extend_from_slice(b"/>\n");
        }
        Op::Stroke { points, closed, width, cap, color, dash } => {
            if points.len() < 2 || !width.is_finite() || *width <= 0.0 || color.a <= 1e-4 {
                return;
            }
            out.extend_from_slice(br#"    <path d=""#);
            push_points(out, points, *closed, ox, oy);
            out.extend_from_slice(br#"" fill="none""#);
            push_stroke_attrs(out, colors, *closed, *width, *cap, *color, *dash);
            out.extend_from_slice(b"/>\n");
        }
    }
}

fn push_stroke_attrs(
    out: &mut Vec<u8>,
    colors: &mut ColorCache,
    closed: bool,
    width: f32,
    cap: LineCap,
    color: Color,
    dash: Option<[f32; 2]>,
) {
    push_paint_attr(out, colors, b"stroke", color);
    out.extend_from_slice(br#" stroke-width=""#);
    fmt_num_bytes(out, width);
    let valid_dash = dash.filter(|[on, off]| on.is_finite() && off.is_finite() && *on > 0.0 && *off > 0.0);
    // `stroke-linecap` has no effect on closed, undashed subpaths in SVG 1.1.
    if !closed || valid_dash.is_some() {
        out.extend_from_slice(br#"" stroke-linecap=""#);
        out.extend_from_slice(match cap {
            LineCap::Butt => b"butt",
            LineCap::Round => b"round",
            LineCap::Square => b"square",
        });
    }
    if let Some([on, off]) = valid_dash {
        out.extend_from_slice(br#"" stroke-dasharray=""#);
        fmt_num_bytes(out, on);
        out.push(b' ');
        fmt_num_bytes(out, off);
    }
    out.extend_from_slice(br#"" stroke-linejoin="round""#);
}

/// Recognizes a 28-point polygon produced by [`super::geometry::rounded_rect`] and returns
/// `[x0, y0, x1, y1, r]`.
fn detect_rounded_rect(points: &[[f32; 2]]) -> Option<[f32; 5]> {
    if points.len() != 4 * QUARTER_ARC.len() {
        return None;
    }
    let (x0, x1, y0, y1) = (points[20][0], points[6][0], points[0][1], points[13][1]);
    let r = x1 - points[0][0];
    if !r.is_finite() || r < 0.5 || !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
        return None;
    }
    let scale = x0.abs().max(x1.abs()).max(y0.abs()).max(y1.abs()).max(1.0);
    let tol = (scale * 1e-5).clamp(1e-4, 0.005);
    if x1 - x0 < 2.0 * r - tol || y1 - y0 < 2.0 * r - tol {
        return None;
    }
    let (xl, xr, yt, yb) = (x0 + r, x1 - r, y0 + r, y1 - r);
    let near = |p: [f32; 2], ex: f32, ey: f32| (p[0] - ex).abs() <= tol && (p[1] - ey).abs() <= tol;
    for (k, &[c, s]) in QUARTER_ARC.iter().enumerate() {
        let (rc, rs) = (r * c, r * s);
        if !near(points[k], xr + rs, yt - rc)
            || !near(points[7 + k], xr + rc, yb + rs)
            || !near(points[14 + k], xl - rs, yb + rc)
            || !near(points[21 + k], xl - rc, yt - rs)
        {
            return None;
        }
    }
    Some([x0, y0, x1, y1, r])
}

/// Emits a rounded rectangle as four SVG 1.1 circular arcs (`A`) and axis-aligned edges (`H`/`V`).
fn push_rounded_rect(out: &mut Vec<u8>, [x0, y0, x1, y1, r]: [f32; 5], ox: f32, oy: f32) -> bool {
    let Some(qr) = quantize_hundredths(r) else { return false };
    let (x0, y0, x1, y1) = (x0 + ox, y0 + oy, x1 + ox, y1 + oy);
    let (mx, my) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    let (xl, xr) = ((x0 + r).min(mx), (x1 - r).max(mx));
    let (yt, yb) = ((y0 + r).min(my), (y1 - r).max(my));
    let (Some(qx0), Some(qy0), Some(qx1), Some(qy1)) = (
        quantize_hundredths(x0),
        quantize_hundredths(y0),
        quantize_hundredths(x1),
        quantize_hundredths(y1),
    ) else {
        return false;
    };
    let (Some(qxl), Some(qxr), Some(qyt), Some(qyb)) = (
        quantize_hundredths(xl),
        quantize_hundredths(xr),
        quantize_hundredths(yt),
        quantize_hundredths(yb),
    ) else {
        return false;
    };
    let mut rbuf = [0u8; 16];
    let r_start = write_hundredths(&mut rbuf, qr);
    let r_bytes = &rbuf[r_start..];
    let push_arc = |out: &mut Vec<u8>, qx: i32, qy: i32| {
        out.push(b'A');
        out.extend_from_slice(r_bytes);
        out.push(b' ');
        out.extend_from_slice(r_bytes);
        out.extend_from_slice(b" 0 0 1 ");
        push_hundredths(out, qx);
        out.push(b' ');
        push_hundredths(out, qy);
    };
    out.push(b'M');
    push_hundredths(out, qxr);
    out.push(b' ');
    push_hundredths(out, qy0);
    push_arc(out, qx1, qyt);
    if qyb != qyt {
        out.push(b'V');
        push_hundredths(out, qyb);
    }
    push_arc(out, qxr, qy1);
    if qxl != qxr {
        out.push(b'H');
        push_hundredths(out, qxl);
    }
    push_arc(out, qx0, qyb);
    if qyt != qyb {
        out.push(b'V');
        push_hundredths(out, qyt);
    }
    push_arc(out, qxl, qy0);
    out.push(b'Z');
    true
}

fn push_points(out: &mut Vec<u8>, points: &[[f32; 2]], closed: bool, ox: f32, oy: f32) {
    if closed
        && let Some(rr) = detect_rounded_rect(points)
        && push_rounded_rect(out, rr, ox, oy)
    {
        return;
    }
    let Some((&[fx, fy], rest)) = points.split_first() else {
        return;
    };
    let (fx, fy) = (fx + ox, fy + oy);
    let mut prev_q = match (quantize_hundredths(fx), quantize_hundredths(fy)) {
        (Some(qx), Some(qy)) => {
            out.push(b'M');
            push_hundredths(out, qx);
            out.push(b' ');
            push_hundredths(out, qy);
            Some((qx, qy))
        }
        _ => {
            out.push(b'M');
            fmt_num_bytes(out, fx);
            out.push(b' ');
            fmt_num_bytes(out, fy);
            None
        }
    };
    let mut emitted_seg = false;
    let last = rest.len().saturating_sub(1);
    for (idx, &[x, y]) in rest.iter().enumerate() {
        let (x, y) = (x + ox, y + oy);
        if let (Some(qx), Some(qy)) = (quantize_hundredths(x), quantize_hundredths(y)) {
            if let Some((px, py)) = prev_q {
                if qx == px && qy == py {
                    // Preserve a zero-length segment on degenerate open strokes so round caps
                    // still paint a dot.
                    if closed || emitted_seg || idx != last {
                        continue;
                    }
                } else if qy == py {
                    out.push(b'H');
                    push_hundredths(out, qx);
                    prev_q = Some((qx, qy));
                    emitted_seg = true;
                    continue;
                } else if qx == px {
                    out.push(b'V');
                    push_hundredths(out, qy);
                    prev_q = Some((qx, qy));
                    emitted_seg = true;
                    continue;
                }
            }
            out.push(b'L');
            push_hundredths(out, qx);
            out.push(b' ');
            push_hundredths(out, qy);
            prev_q = Some((qx, qy));
        } else {
            out.push(b'L');
            fmt_num_bytes(out, x);
            out.push(b' ');
            fmt_num_bytes(out, y);
            prev_q = None;
        }
        emitted_seg = true;
    }
    if closed {
        out.push(b'Z');
    }
}

fn emit_label(
    out: &mut Vec<u8>,
    colors: &mut ColorCache,
    indent: &[u8],
    text: &str,
    code: &Code,
    layout: LabelLayout,
) {
    if text.is_empty() || layout.color.a <= 1e-4 {
        return;
    }
    let lines = crate::compat::text::measure_lines(text, layout.font, layout.wrap.then_some(layout.size[0] + 2.0));
    if lines.is_empty() {
        return;
    }
    let (anchor_x, anchor) = match layout.align {
        Align::Center => (layout.at[0] + layout.size[0] * 0.5, "middle"),
        Align::End => (layout.at[0] + layout.size[0], "end"),
        Align::Start => (layout.at[0], "start"),
    };
    let family = svg_font_family_escaped(layout.font.family);
    let mono_pt = if code.is_empty() { 0.0 } else { super::code::mono_size(layout.font) };

    if lines.len() == 1 {
        let (ref range, baseline) = lines[0];
        if text.get(range.clone()).unwrap_or("").is_empty() {
            return;
        }
        out.extend_from_slice(indent);
        out.extend_from_slice(br#"<text x=""#);
        fmt_num_bytes(out, anchor_x);
        out.extend_from_slice(br#"" y=""#);
        fmt_num_bytes(out, layout.at[1] + baseline);
        out.push(b'"');
        push_text_attrs(out, colors, layout.color, layout.font, &family, anchor);
        out.push(b'>');
        push_runs(out, text, code, mono_pt, range.clone());
        out.extend_from_slice(b"</text>\n");
        return;
    }

    out.extend_from_slice(indent);
    out.extend_from_slice(br#"<text x=""#);
    fmt_num_bytes(out, anchor_x);
    out.push(b'"');
    push_text_attrs(out, colors, layout.color, layout.font, &family, anchor);
    out.push(b'>');
    for (range, baseline) in lines {
        if text.get(range.clone()).unwrap_or("").is_empty() {
            continue;
        }
        out.extend_from_slice(br#"<tspan x=""#);
        fmt_num_bytes(out, anchor_x);
        out.extend_from_slice(br#"" y=""#);
        fmt_num_bytes(out, layout.at[1] + baseline);
        out.extend_from_slice(br#"">"#);
        push_runs(out, text, code, mono_pt, range);
        out.extend_from_slice(b"</tspan>");
    }
    out.extend_from_slice(b"</text>\n");
}

/// `text` in `range`, its `code` in nested monospace `<tspan>`s.
fn push_runs(out: &mut Vec<u8>, text: &str, code: &Code, mono_pt: f32, range: std::ops::Range<usize>) {
    if code.is_empty() {
        push_xml_escaped_bytes(out, text.get(range).unwrap_or(""));
        return;
    }
    let mut at = range.start;
    for r in code.ranges.iter().filter(|r| r.end > range.start && r.start < range.end) {
        let (s, e) = (r.start.max(range.start), r.end.min(range.end));
        push_xml_escaped_bytes(out, text.get(at..s).unwrap_or(""));
        out.extend_from_slice(br#"<tspan font-family=""#);
        out.extend_from_slice(MONO_SVG_FAMILY.as_bytes());
        out.extend_from_slice(br#"" font-size=""#);
        fmt_num_bytes(out, mono_pt);
        out.extend_from_slice(br#"">"#);
        push_xml_escaped_bytes(out, text.get(s..e).unwrap_or(""));
        out.extend_from_slice(b"</tspan>");
        at = e;
    }
    push_xml_escaped_bytes(out, text.get(at..range.end).unwrap_or(""));
}

fn push_text_attrs(
    out: &mut Vec<u8>,
    colors: &mut ColorCache,
    color: Color,
    font: TextStyle,
    family_escaped: &str,
    anchor: &str,
) {
    push_paint_attr(out, colors, b"fill", color);
    out.extend_from_slice(br#" font-family=""#);
    out.extend_from_slice(family_escaped.as_bytes());
    out.extend_from_slice(br#"" font-size=""#);
    fmt_num_bytes(out, font.size);
    out.push(b'"');
    if (font.weight - 400.0).abs() >= 0.5 {
        out.extend_from_slice(br#" font-weight=""#);
        fmt_num_bytes(out, font.weight.round());
        out.push(b'"');
    }
    if font.italic {
        out.extend_from_slice(br#" font-style="italic""#);
    }
    if anchor != "start" {
        out.extend_from_slice(br#" text-anchor=""#);
        out.extend_from_slice(anchor.as_bytes());
        out.push(b'"');
    }
}

fn svg_font_family_escaped(family: crate::compat::tok::Family) -> Cow<'static, str> {
    match family {
        crate::compat::tok::Family::Sans => Cow::Borrowed(SANS_SVG_FAMILY_ESCAPED),
        crate::compat::tok::Family::Mono | crate::compat::tok::Family::SystemMono => Cow::Borrowed(MONO_SVG_FAMILY),
        crate::compat::tok::Family::Named(list) => {
            let mut raw_out = String::new();
            let mut clean = String::new();
            for raw in list.split(',') {
                clean.clear();
                clean.extend(
                    raw.trim()
                        .trim_matches(['\'', '"'])
                        .chars()
                        .filter(|&c| !c.is_control() && !matches!(c, '"' | '\'' | ';' | '(' | ')' | '<' | '>')),
                );
                let trimmed = clean.trim();
                if trimmed.is_empty() || trimmed.as_bytes().windows(3).any(|w| w.eq_ignore_ascii_case(b"url")) {
                    continue;
                }
                if raw_out.is_empty() {
                    raw_out.reserve(list.len() + 16);
                } else {
                    raw_out.push_str(", ");
                }
                if trimmed.contains(char::is_whitespace) {
                    raw_out.push('\'');
                    raw_out.push_str(trimmed);
                    raw_out.push('\'');
                } else {
                    raw_out.push_str(trimmed);
                }
            }
            if raw_out.is_empty() {
                Cow::Borrowed("system-ui, sans-serif")
            } else {
                raw_out.push_str(", sans-serif");
                let mut escaped = String::with_capacity(raw_out.len() + 8);
                push_xml_escaped(&mut escaped, &raw_out);
                Cow::Owned(escaped)
            }
        }
    }
}

fn push_paint_attr(out: &mut Vec<u8>, colors: &mut ColorCache, attr: &[u8], c: Color) {
    if c.a <= 1e-4 {
        out.push(b' ');
        out.extend_from_slice(attr);
        out.extend_from_slice(br#"="none""#);
        return;
    }
    let hex = colors.hex(c);
    out.push(b' ');
    out.extend_from_slice(attr);
    out.extend_from_slice(b"=\"#");
    out.extend_from_slice(&hex);
    out.push(b'"');
    let a = c.a.clamp(0.0, 1.0);
    if a < 0.999 {
        out.push(b' ');
        out.extend_from_slice(attr);
        out.extend_from_slice(br#"-opacity=""#);
        fmt_alpha_bytes(out, a);
        out.push(b'"');
    }
}

#[cfg(test)]
#[path = "svg_tests.rs"]
mod tests;
