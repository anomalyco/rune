//! Backgrounds, borders and per-corner radii for padded [`SpanBox`] ranges.
use crate::*;

/// Emits one [`PaintedDeco`] per line fragment of each painted [`SpanBoxRun`] in `layout`
/// (device px, layout top-left at `origin`). Distinct boxes are never merged across adjacent
/// ranges, and horizontal edges snap cleanly so adjacent chips (such as `from:` + `ada`) meet
/// without overlapping or leaving a gap.
#[doc(hidden)]
pub fn span_box_decorations(
    layout: &Layout<Ink>,
    span_boxes: &[SpanBoxRun],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<PaintedDeco>,
) {
    span_box_decorations_in_lines(layout, 0..layout.len(), span_boxes, size, scale, origin, out);
}

/// Like [`span_box_decorations`], restricted to visual lines inside `lines`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn span_box_decorations_in_lines(
    layout: &Layout<Ink>,
    lines: std::ops::Range<usize>,
    span_boxes: &[SpanBoxRun],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<PaintedDeco>,
) {
    if span_boxes.is_empty() || lines.is_empty() {
        return;
    }
    for (i, sb) in span_boxes.iter().enumerate() {
        if !sb.style.is_painted() {
            continue;
        }
        let (a, b) = (sb.start as usize, sb.end as usize);
        if a >= b {
            continue;
        }
        let boxes = range_boxes(layout, a, b, false);
        if boxes.is_empty() {
            continue;
        }
        let lead_id = SPAN_BOX | (i as u64) << 1;
        let trail_id = lead_id | 1;
        let fill = sb.style.bg_color().unwrap_or(Color::TRANSPARENT);
        let ring = sb.style.border_ring().map(|(c, w)| (c, w * scale));
        let raw_corners = sb.style.corner_radii().map(|r| r * scale);
        for (bi, &(bb, line_idx)) in boxes.iter().enumerate() {
            if !lines.contains(&line_idx) {
                continue;
            }
            let Some(line) = layout.get(line_idx) else { continue };
            let (gx0, gx1) = (bb.x0 as f32, bb.x1 as f32);
            if gx1 <= gx0 {
                continue;
            }
            let multi_frag_on_line = (bi > 0 && boxes[bi - 1].1 == line_idx)
                || (bi + 1 < boxes.len() && boxes[bi + 1].1 == line_idx);
            let (mut x0, mut x1) = (gx0, gx1);
            let mut lead_box = None;
            let mut trail_box = None;
            let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut any_min_y, mut any_max_y) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut frag_start, mut frag_end) = (usize::MAX, 0usize);
            let mut left_cl: Option<(f32, usize, bool)> = None;
            let mut right_cl: Option<(f32, usize)> = None;
            for item in line.items() {
                match item {
                    PositionedLayoutItem::InlineBox(ib) if ib.id == lead_id => lead_box = Some(ib),
                    PositionedLayoutItem::InlineBox(ib) if ib.id == trail_id => trail_box = Some(ib),
                    PositionedLayoutItem::GlyphRun(gr) => {
                        let run = gr.run();
                        let r = run.text_range();
                        if r.start < b && a < r.end {
                            let fm = run.font_metrics();
                            let rb = gr.baseline();
                            let (ry0, ry1) = (rb - fm.ascent, rb + fm.descent.abs());
                            any_min_y = any_min_y.min(ry0);
                            any_max_y = any_max_y.max(ry1);
                            if gr.advance() <= 0.0
                                || (gr.offset() + gr.advance() > gx0 + 1e-3 && gr.offset() < gx1 - 1e-3)
                            {
                                min_y = min_y.min(ry0);
                                max_y = max_y.max(ry1);
                                if !is_hidden_size(run.font_size()) {
                                    let run_rtl = run.is_rtl();
                                    let mut cx = gr.offset();
                                    for cl in run.visual_clusters() {
                                        let adv = cl.advance();
                                        let cr = cl.text_range();
                                        let hit = if adv > 0.0 {
                                            cx + adv > gx0 + 1e-3 && cx < gx1 - 1e-3
                                        } else {
                                            cx >= gx0 - 0.25 && cx <= gx1 + 0.25
                                        };
                                        if cr.start < b && a < cr.end && hit {
                                            let cs = cr.start.max(a);
                                            let ce = cr.end.min(b);
                                            frag_start = frag_start.min(cs);
                                            frag_end = frag_end.max(ce);
                                            if adv > 0.0 {
                                                if left_cl.is_none_or(|(lx, _, _)| cx < lx) {
                                                    left_cl = Some((cx, cs, run_rtl));
                                                }
                                                let cx1 = cx + adv;
                                                if right_cl.is_none_or(|(rx, _)| cx1 >= rx) {
                                                    right_cl = Some((cx1, cs));
                                                }
                                            }
                                        }
                                        cx += adv;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(ref lb) = lead_box {
                if (lb.x + lb.width - gx0).abs() < 1.5 {
                    x0 = x0.min(lb.x);
                } else if (lb.x - gx1).abs() < 1.5 {
                    x1 = x1.max(lb.x + lb.width);
                }
            }
            if let Some(tb) = trail_box {
                if (tb.x - gx1).abs() < 1.5 {
                    x1 = x1.max(tb.x + tb.width);
                } else if (tb.x + tb.width - gx0).abs() < 1.5 {
                    x0 = x0.min(tb.x);
                }
            }
            let (ry0, ry1) = if min_y <= max_y {
                (min_y, max_y)
            } else if any_min_y <= any_max_y {
                (any_min_y, any_max_y)
            } else {
                let m = line.metrics();
                (m.baseline - size * scale * 0.95, m.baseline + size * scale * 0.25)
            };
            let top = (origin[1] + ry0 - sb.style.pad_top() * scale).round();
            let bot = (origin[1] + ry1 + sb.style.pad_bottom() * scale).round();
            let l = (origin[0] + x0).round();
            let r = (origin[0] + x1).round();
            let rect = [l, top, (r - l).max(0.0), (bot - top).max(0.0)];
            if rect[2] <= 0.0 || rect[3] <= 0.0 {
                continue;
            }
            let lr = line.text_range();
            let (fs, fe) = if multi_frag_on_line && frag_start < frag_end {
                (frag_start, frag_end)
            } else {
                (lr.start.max(a), lr.end.min(b))
            };
            let has_start = !sb.style.is_open_start() && fs <= a && a < fe;
            let has_end = !sb.style.is_open_end() && fs < b && b <= fe;
            let frag_rtl = match (left_cl, right_cl) {
                (Some((_, lb, l_rtl)), Some((_, rb))) => match lb.cmp(&rb) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => l_rtl,
                },
                _ => layout.is_rtl(),
            };
            let (keep_left, keep_right) = if has_start && has_end {
                (true, true)
            } else if frag_rtl {
                (has_end, has_start)
            } else {
                (has_start, has_end)
            };
            let half = rect[2].min(rect[3]) * 0.5;
            let corners = [
                if keep_left { raw_corners[0].min(half) } else { 0.0 },
                if keep_right { raw_corners[1].min(half) } else { 0.0 },
                if keep_right { raw_corners[2].min(half) } else { 0.0 },
                if keep_left { raw_corners[3].min(half) } else { 0.0 },
            ];
            let ring_sides = ring.and_then(|(_, w)| {
                (!keep_left || !keep_right).then_some([
                    w,
                    if keep_right { w } else { 0.0 },
                    w,
                    if keep_left { w } else { 0.0 },
                ])
            });
            let byte = fe.saturating_sub(1) as u32;
            let mut deco = PaintedDeco::with_corners(
                Deco { rect, color: fill, radius: 0.0 },
                ring,
                corners,
                byte,
            )
            .with_line(line_idx as u32);
            if let Some(sides) = ring_sides {
                deco = deco.with_ring_sides(sides);
            }
            out.push(deco);
        }
    }
}

#[cfg(test)]
#[path = "box_decos_tests.rs"]
mod tests;
