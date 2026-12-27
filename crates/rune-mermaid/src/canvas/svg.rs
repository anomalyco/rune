//! Static, self-contained SVG serialization for a laid-out Mermaid [`Scene`].
//!
//! Emits plain SVG 1.1 geometry (`<rect>`, `<path>`, `<text>`/`<tspan>`) with no scripts,
//! embedded images, external fonts, or `url()` references so the output is safe for rich copy,
//! HTML/DOCX/PDF export, and lightbox save-as-SVG.

use std::borrow::Cow;

use crate::compat::{Align, Color, LineCap, TextStyle};

use super::model::Code;
use super::{CARD_PAD, Op, Scene, TITLE_GAP, measure, title_font};
use crate::DiagramStyle;

const MONO_SVG_FAMILY: &str = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";
const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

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

    let mut out = String::with_capacity(2048 + scene.ops.len() * 64 + scene.labels.len() * 96);
    out.push_str(r#"<svg xmlns="http://www.w3.org/2000/svg" width=""#);
    fmt_num(&mut out, total_w);
    out.push_str(r#"" height=""#);
    fmt_num(&mut out, total_h);
    out.push_str(r#"" viewBox="0 0 "#);
    fmt_num(&mut out, total_w);
    out.push(' ');
    fmt_num(&mut out, total_h);
    out.push_str("\">\n");

    if framed {
        let bw = 0.5f32;
        out.push_str(r#"  <rect x="0.25" y="0.25" width=""#);
        fmt_num(&mut out, (total_w - bw).max(0.0));
        out.push_str(r#"" height=""#);
        fmt_num(&mut out, (total_h - bw).max(0.0));
        out.push_str(r#"" rx="6" ry="6""#);
        push_paint_attr(&mut out, "fill", paint.surface);
        if paint.surface_border.a > 1e-4 {
            push_paint_attr(&mut out, "stroke", paint.surface_border);
            out.push_str(r#" stroke-width="0.5""#);
        }
        out.push_str("/>\n");
    }

    if let Some(t) = &title_m {
        let layout = LabelLayout {
            at: [(total_w - t.size[0]) * 0.5, pad], size: t.size, font: title_style,
            color: paint.text, wrap: t.wrap, align: Align::Center,
        };
        emit_label(&mut out, "  ", &t.text, &t.code, layout);
    }

    let dx = (total_w - scene.size[0]) * 0.5;
    let dy = pad + title_h;
    let scaled = (scene.scale - 1.0).abs() > 1e-4;
    let shifted = dx.abs() > 1e-3 || dy.abs() > 1e-3;
    out.push_str("  <g");
    if shifted || scaled {
        out.push_str(r#" transform=""#);
        if shifted {
            out.push_str("translate(");
            fmt_num(&mut out, dx);
            out.push(' ');
            fmt_num(&mut out, dy);
            out.push(')');
        }
        if scaled {
            if shifted {
                out.push(' ');
            }
            out.push_str("scale(");
            fmt_num(&mut out, scene.scale);
            out.push(')');
        }
        out.push('"');
    }
    out.push_str(">\n");

    let [ox, oy] = scene.ops_offset;
    for op in &scene.ops {
        emit_op(&mut out, op, ox, oy);
    }
    for l in &scene.labels {
        let layout = LabelLayout {
            at: l.at, size: l.size, font: l.font, color: l.color, wrap: l.wrap, align: l.align,
        };
        emit_label(&mut out, "    ", &l.text, &l.code, layout);
    }

    out.push_str("  </g>\n</svg>\n");
    out
}

fn emit_op(out: &mut String, op: &Op, ox: f32, oy: f32) {
    match op {
        Op::Fill(points, color) => {
            if points.len() < 3 || color.a <= 1e-4 {
                return;
            }
            out.push_str(r#"    <path d=""#);
            push_points(out, points, true, ox, oy);
            out.push('"');
            push_paint_attr(out, "fill", *color);
            out.push_str("/>\n");
        }
        Op::Stroke { points, closed, width, cap, color, dash } => {
            if points.len() < 2 || !width.is_finite() || *width <= 0.0 || color.a <= 1e-4 {
                return;
            }
            out.push_str(r#"    <path d=""#);
            push_points(out, points, *closed, ox, oy);
            out.push_str(r#"" fill="none""#);
            push_paint_attr(out, "stroke", *color);
            out.push_str(r#" stroke-width=""#);
            fmt_num(out, *width);
            out.push_str(r#"" stroke-linecap=""#);
            out.push_str(match cap {
                LineCap::Butt => "butt",
                LineCap::Round => "round",
                LineCap::Square => "square",
            });
            if let Some([on, off]) = dash
                && on.is_finite()
                && off.is_finite()
                && *on > 0.0
                && *off > 0.0
            {
                out.push_str(r#"" stroke-dasharray=""#);
                fmt_num(out, *on);
                out.push(' ');
                fmt_num(out, *off);
            }
            out.push_str(r#"" stroke-linejoin="round"/>"#);
            out.push('\n');
        }
    }
}

fn push_points(out: &mut String, points: &[[f32; 2]], closed: bool, ox: f32, oy: f32) {
    for (i, &[x, y]) in points.iter().enumerate() {
        out.push(if i == 0 { 'M' } else { 'L' });
        fmt_num(out, x + ox);
        out.push(' ');
        fmt_num(out, y + oy);
        if i + 1 < points.len() {
            out.push(' ');
        }
    }
    if closed {
        out.push_str(" Z");
    }
}

fn emit_label(out: &mut String, indent: &str, text: &str, code: &Code, layout: LabelLayout) {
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
    let family = svg_font_family(layout.font.family);
    let mono_pt = if code.is_empty() { 0.0 } else { super::code::mono_size(layout.font) };

    if lines.len() == 1 {
        let (ref range, baseline) = lines[0];
        if text.get(range.clone()).unwrap_or("").is_empty() {
            return;
        }
        out.push_str(indent);
        out.push_str(r#"<text x=""#);
        fmt_num(out, anchor_x);
        out.push_str(r#"" y=""#);
        fmt_num(out, layout.at[1] + baseline);
        out.push('"');
        push_text_attrs(out, layout.color, layout.font, &family, anchor);
        out.push('>');
        push_runs(out, text, code, mono_pt, range.clone());
        out.push_str("</text>\n");
        return;
    }

    out.push_str(indent);
    out.push_str(r#"<text x=""#);
    fmt_num(out, anchor_x);
    out.push('"');
    push_text_attrs(out, layout.color, layout.font, &family, anchor);
    out.push('>');
    for (range, baseline) in lines {
        if text.get(range.clone()).unwrap_or("").is_empty() {
            continue;
        }
        out.push_str(r#"<tspan x=""#);
        fmt_num(out, anchor_x);
        out.push_str(r#"" y=""#);
        fmt_num(out, layout.at[1] + baseline);
        out.push_str(r#"">"#);
        push_runs(out, text, code, mono_pt, range);
        out.push_str("</tspan>");
    }
    out.push_str("</text>\n");
}

/// `text` in `range`, its `code` in nested monospace `<tspan>`s.
fn push_runs(out: &mut String, text: &str, code: &Code, mono_pt: f32, range: std::ops::Range<usize>) {
    if code.is_empty() {
        push_xml_escaped(out, text.get(range).unwrap_or(""));
        return;
    }
    let mut at = range.start;
    for r in code.ranges.iter().filter(|r| r.end > range.start && r.start < range.end) {
        let (s, e) = (r.start.max(range.start), r.end.min(range.end));
        push_xml_escaped(out, text.get(at..s).unwrap_or(""));
        out.push_str(r#"<tspan font-family=""#);
        out.push_str(MONO_SVG_FAMILY);
        out.push_str(r#"" font-size=""#);
        fmt_num(out, mono_pt);
        out.push_str(r#"">"#);
        push_xml_escaped(out, text.get(s..e).unwrap_or(""));
        out.push_str("</tspan>");
        at = e;
    }
    push_xml_escaped(out, text.get(at..range.end).unwrap_or(""));
}

fn push_text_attrs(out: &mut String, color: Color, font: TextStyle, family: &str, anchor: &str) {
    push_paint_attr(out, "fill", color);
    out.push_str(r#" font-family=""#);
    push_xml_escaped(out, family);
    out.push_str(r#"" font-size=""#);
    fmt_num(out, font.size);
    out.push('"');
    if (font.weight - 400.0).abs() >= 0.5 {
        out.push_str(r#" font-weight=""#);
        fmt_num(out, font.weight.round());
        out.push('"');
    }
    if font.italic {
        out.push_str(r#" font-style="italic""#);
    }
    if anchor != "start" {
        out.push_str(r#" text-anchor=""#);
        out.push_str(anchor);
        out.push('"');
    }
}

fn svg_font_family(family: crate::compat::tok::Family) -> Cow<'static, str> {
    match family {
        crate::compat::tok::Family::Sans => {
            Cow::Borrowed("system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif")
        }
        crate::compat::tok::Family::Mono | crate::compat::tok::Family::SystemMono => Cow::Borrowed(MONO_SVG_FAMILY),
        crate::compat::tok::Family::Named(list) => {
            let mut out = String::new();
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
                if out.is_empty() {
                    out.reserve(list.len() + 16);
                } else {
                    out.push_str(", ");
                }
                if trimmed.contains(char::is_whitespace) {
                    out.push('\'');
                    out.push_str(trimmed);
                    out.push('\'');
                } else {
                    out.push_str(trimmed);
                }
            }
            if out.is_empty() {
                Cow::Borrowed("system-ui, sans-serif")
            } else {
                out.push_str(", sans-serif");
                Cow::Owned(out)
            }
        }
    }
}

fn push_paint_attr(out: &mut String, attr: &str, c: Color) {
    if c.a <= 1e-4 {
        out.push(' ');
        out.push_str(attr);
        out.push_str(r#"="none""#);
        return;
    }
    let ch = |v: f32| -> u8 {
        let s = crate::compat::color::srgb_encode(v.clamp(0.0, 1.0));
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let (r, g, b) = (ch(c.r), ch(c.g), ch(c.b));
    out.push(' ');
    out.push_str(attr);
    out.push_str("=\"#");
    crate::syntax::push_hex_byte(out, r);
    crate::syntax::push_hex_byte(out, g);
    crate::syntax::push_hex_byte(out, b);
    out.push('"');
    let a = c.a.clamp(0.0, 1.0);
    if a < 0.999 {
        out.push(' ');
        out.push_str(attr);
        out.push_str(r#"-opacity=""#);
        fmt_alpha(out, a);
        out.push('"');
    }
}

pub(crate) fn fmt_num(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let scaled = (v * 100.0).round();
    if scaled.is_finite() {
        let r = if scaled == 0.0 { 0.0 } else { scaled / 100.0 };
        crate::syntax::push_trimmed_fixed(out, f64::from(r), 2);
    } else {
        crate::syntax::push_trimmed_fixed(out, f64::from(v), 0);
    }
}

pub(crate) fn fmt_alpha(out: &mut String, a: f32) {
    let r = (a * 1000.0).round() / 1000.0;
    crate::syntax::push_trimmed_fixed(out, f64::from(r), 3);
}

#[inline]
const fn splat(b: u8) -> u64 { (b as u64) * SWAR_LO }

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ splat(b);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn find_xml_special(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let lo = w & SWAR_LO7;
        // Carry-free `< 0x20` test: `0x7f + 0x60 = 0xdf < 0x100`, so lanes never carry across bytes.
        let ctrl = !w & !lo.wrapping_add(splat(0x60)) & SWAR_HI;
        let special = ctrl | eq_byte(w, b'&') | eq_byte(w, b'<') | eq_byte(w, b'>') | eq_byte(w, b'"') | eq_byte(w, b'\'');
        if special != 0 {
            return idx * 8 + (special.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b < 0x20 || matches!(b, b'&' | b'<' | b'>' | b'"' | b'\'') {
            return base + idx;
        }
    }
    bytes.len()
}

pub(super) fn push_xml_escaped(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let (mut last, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        i += find_xml_special(&bytes[i..]);
        if i == bytes.len() {
            break;
        }
        let replacement = match bytes[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            _ => "",
        };
        out.push_str(&text[last..i]);
        out.push_str(replacement);
        i += 1;
        last = i;
    }
    out.push_str(&text[last..]);
}

#[cfg(test)]
#[path = "svg_tests.rs"]
mod tests;
