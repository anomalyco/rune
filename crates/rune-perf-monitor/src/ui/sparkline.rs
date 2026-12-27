//! Process memory area sparkline vector builder (`MemorySpark` / `MemorySparkMini`).
//!
//! Pairs primary resident memory apples-to-apples: macOS `footprint`, Windows
//! `anonymous_resident` (`PrivateWorkingSetSize`), or `resident` (`VmRSS` / `WorkingSetSize`).

use rune::{Color, LineCap, Shape, ShapeGradient};

use crate::ui::charts::hairline;
use crate::ui::snapshot::PanelSnapshot;
use crate::ui::theme::PerfTheme;
use crate::ui::waterfall::{MAX_DASHES, bounded_dash_plan};

fn push_dashed_polyline(
    mut shape: Shape,
    pts: &[[f32; 2]],
    width: f32,
    dash: [f32; 2],
    color: Color,
) -> Shape {
    const EPS: f64 = 1e-6;
    let (mut dash_on, mut dash_off) = (f64::from(dash[0]), f64::from(dash[1]));
    let mut period = dash_on + dash_off;
    if pts.len() < 2 || !(period.is_finite() && dash_on > EPS && dash_off > EPS) {
        return shape;
    }
    let mut total_len = 0.0f64;
    for seg in pts.windows(2) {
        let len = (f64::from(seg[1][0]) - f64::from(seg[0][0]))
            .hypot(f64::from(seg[1][1]) - f64::from(seg[0][1]));
        if len.is_finite() && len > EPS {
            total_len += len;
        }
    }
    if !(total_len.is_finite() && total_len > EPS) {
        return shape;
    }
    let max_span = period * (MAX_DASHES as f64);
    if total_len > max_span {
        let scale_up = total_len / max_span;
        dash_on *= scale_up;
        dash_off *= scale_up;
        period = dash_on + dash_off;
        if !(period.is_finite() && dash_on > EPS && dash_off > EPS) {
            return shape;
        }
    }
    let flush = |s: Shape, run: &mut Vec<[f32; 2]>| -> Shape {
        if run.len() >= 2 {
            s.stroke_with(std::mem::take(run), false, width, LineCap::Butt, color)
        } else {
            run.clear();
            s
        }
    };
    let mut phase = 0.0f64;
    let mut run: Vec<[f32; 2]> = Vec::new();
    let mut steps_left = MAX_DASHES
        .saturating_mul(4)
        .saturating_add(pts.len().saturating_mul(2));
    'outer: for seg in pts.windows(2) {
        let (x0, y0) = (f64::from(seg[0][0]), f64::from(seg[0][1]));
        let (x1, y1) = (f64::from(seg[1][0]), f64::from(seg[1][1]));
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = dx.hypot(dy);
        if !(len.is_finite() && len > EPS) {
            continue;
        }
        let inv = 1.0 / len;
        let mut cursor = 0.0f64;
        while cursor < len - EPS {
            if steps_left == 0 {
                break 'outer;
            }
            steps_left -= 1;
            let on = phase < dash_on;
            let rem = if on { dash_on - phase } else { period - phase };
            if rem <= EPS {
                if on {
                    phase = dash_on;
                    shape = flush(shape, &mut run);
                } else {
                    phase = 0.0;
                }
                continue;
            }
            let next = (cursor + rem.min(len - cursor)).min(len);
            if next <= cursor {
                break;
            }
            if on {
                if run.is_empty() {
                    let t0 = cursor * inv;
                    run.push([(x0 + dx * t0) as f32, (y0 + dy * t0) as f32]);
                }
                let t1 = next * inv;
                run.push([(x0 + dx * t1) as f32, (y0 + dy * t1) as f32]);
            } else {
                shape = flush(shape, &mut run);
            }
            phase += next - cursor;
            if on && phase >= dash_on - EPS {
                phase = dash_on;
                shape = flush(shape, &mut run);
            } else if !on && phase >= period - EPS {
                phase = 0.0;
            }
            cursor = next;
        }
    }
    flush(shape, &mut run)
}

pub(crate) fn build_memory_spark(
    mut shape: Shape,
    snap: &PanelSnapshot,
    theme: &PerfTheme,
    w: f32,
    h: f32,
    scale: f32,
    mini: bool,
    is_windows: bool,
) -> Shape {
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return shape;
    }
    let sc = if scale.is_finite() && scale > 0.0 {
        scale.max(0.25)
    } else {
        1.0
    };
    let samples = &snap.process.samples;
    let Some(latest) = samples.last() else {
        return shape;
    };
    let use_fp = latest.footprint_bytes.is_some();
    let use_pws = !use_fp && is_windows && latest.anonymous_resident_bytes.is_some();

    let mut primary = Vec::with_capacity(samples.len());
    let mut heap = if mini {
        Vec::new()
    } else {
        Vec::with_capacity(samples.len())
    };
    let mut peak_val: Option<f64> = None;
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut t_min, mut t_max) = (f64::INFINITY, f64::NEG_INFINITY);

    for (i, s) in samples.iter().enumerate() {
        let at = if s.at_ms.is_finite() {
            s.at_ms
        } else {
            (i as f64) * 1_000.0
        };
        t_min = t_min.min(at);
        t_max = t_max.max(at);
        let (raw_v, raw_pk) = match (use_fp, use_pws) {
            (true, _) => (s.footprint_bytes, s.footprint_peak_bytes),
            (false, true) => (s.anonymous_resident_bytes, None),
            (false, false) => (s.resident_bytes, s.resident_peak_bytes),
        };
        if let Some(v) = raw_v.map(|b| b as f64) {
            primary.push((i, at, v));
            (lo, hi) = (lo.min(v), hi.max(v));
        }
        if let Some(pk) = raw_pk.map(|b| b as f64) {
            peak_val = Some(peak_val.map_or(pk, |cur| cur.max(pk)));
        }
        if !mini && let Some(hb) = s.heap_live_bytes.filter(|&b| b >= 0).map(|b| b as f64) {
            heap.push((i, at, hb));
            (lo, hi) = (lo.min(hb), hi.max(hb));
        }
    }
    if !mini && let Some(pk) = peak_val {
        hi = hi.max(pk);
    }
    if primary.len() < 2 || !lo.is_finite() || !hi.is_finite() {
        return shape;
    }

    let px = 1.0 / sc;
    let pad_x = ((w - 1.0) * 0.5).clamp(0.0, if mini { 2.0 } else { 4.0 });
    let pad_top = ((h - 1.0) * 0.5).clamp(0.0, if mini { 2.5 } else { 5.0 });
    let pad_bot = (h - 1.0 - pad_top).clamp(0.0, if mini { 2.0 } else { 3.0 });
    let (plot_w, plot_h) = ((w - pad_x * 2.0).max(1.0), (h - pad_top - pad_bot).max(1.0));
    let (x_max, y_bot) = ((pad_x + plot_w).min(w), (pad_top + plot_h).min(h));

    let span = (hi - lo).max(hi * 0.08).max(1.0);
    let (min_v, max_v) = ((lo - span * 0.08).max(0.0), hi + span * 0.08);
    let range = max_v - min_v;
    if !range.is_finite() || range <= 0.0 {
        return shape;
    }
    let inv_v = f64::from(plot_h) / range.max(1.0);
    let t_span = if t_max > t_min { t_max - t_min } else { 0.0 };
    let inv_count = 1.0 / (samples.len().saturating_sub(1).max(1) as f64);
    let x_of = |i: usize, at: f64| {
        let f = if t_span > 0.0 {
            (at - t_min) / t_span
        } else {
            (i as f64) * inv_count
        };
        (pad_x + (f as f32) * plot_w).clamp(pad_x, x_max)
    };
    let y_of = |v: f64| (pad_top + plot_h - ((v - min_v) * inv_v) as f32).clamp(0.0, y_bot);

    let climbing = snap.process.slope_mb_per_sec().is_some_and(|s| s >= 0.25);
    let line_color = if climbing {
        theme.amber
    } else {
        theme.mem_line
    };
    if !mini && let Some(pk) = peak_val {
        let line_h = hairline(px, h);
        let yp = y_of(pk).clamp(0.0, (h - line_h).max(0.0));
        let (count, eff_pitch, eff_dash) = bounded_dash_plan(pad_x, x_max, 3.0, 7.0);
        let (x_start, x_end) = (f64::from(pad_x), f64::from(x_max));
        for idx in 0..count {
            let x64 = x_start + (idx as f64) * eff_pitch;
            let dw = eff_dash.min(x_end - x64) as f32;
            let x = x64 as f32;
            if x.is_finite() && dw.is_finite() && dw > 0.0 {
                shape = shape.rect([x, yp, dw, line_h], theme.mem_peak);
            }
        }
    }

    let mut line_pts: Vec<[f32; 2]> = Vec::with_capacity(primary.len());
    for &(i, at, v) in &primary {
        let (mut x, y) = (x_of(i, at), y_of(v));
        if let Some(&[px0, py0]) = line_pts.last() {
            x = x.max(px0);
            if (x - px0).abs() <= 1e-4 && (y - py0).abs() <= 1e-4 {
                continue;
            }
        }
        line_pts.push([x, y]);
    }
    let (Some(&first), Some(&last)) = (line_pts.first(), line_pts.last()) else {
        return shape;
    };

    if line_pts.len() >= 2
        && last[0] > first[0] + 1e-4
        && line_pts.iter().any(|p| p[1] < y_bot - 1e-3)
    {
        let mut poly = Vec::with_capacity(line_pts.len() + 2);
        poly.extend_from_slice(&line_pts);
        if last[1] < y_bot - 1e-4 {
            poly.push([last[0], y_bot]);
        }
        if first[1] < y_bot - 1e-4 {
            poly.push([first[0], y_bot]);
        }
        let grad = ShapeGradient::linear(
            [0.0, pad_top],
            [0.0, y_bot],
            [
                (0.0, line_color.alpha(theme.ram_grad_top)),
                (1.0, line_color.alpha(0.0)),
            ],
        );
        shape = shape.fill_gradient(poly, grad);
    }

    if !mini
        && let Some(rest_at) = snap
            .process
            .last_rest_reclaim_at_ms
            .filter(|v| v.is_finite())
        && t_span > 0.0
        && (t_min..=t_max).contains(&rest_at)
    {
        let tick_w = hairline(px, w);
        let rx = (pad_x + (((rest_at - t_min) / t_span) as f32) * plot_w)
            .clamp(0.0, (w - tick_w).max(0.0));
        let y_start = (pad_top - 1.0).max(0.0);
        let (count, eff_pitch, eff_dash) = bounded_dash_plan(y_start, y_bot, 2.0, 4.0);
        let (y0_64, y1_64) = (f64::from(y_start), f64::from(y_bot));
        for idx in 0..count {
            let y64 = y0_64 + (idx as f64) * eff_pitch;
            let dh = eff_dash.min(y1_64 - y64) as f32;
            let y = y64 as f32;
            if y.is_finite() && dh.is_finite() && dh > 0.0 {
                shape = shape.rect([rx, y, tick_w, dh], theme.mem_rest);
            }
        }
    }

    if !mini && heap.len() >= 2 {
        let heap_pts: Vec<[f32; 2]> = heap
            .iter()
            .map(|&(i, at, v)| [x_of(i, at), y_of(v)])
            .collect();
        shape = push_dashed_polyline(shape, &heap_pts, 0.9, [2.5, 2.5], theme.mem_heap);
    }

    if line_pts.len() >= 2 {
        shape = shape.stroke(line_pts, if mini { 1.2 } else { 1.5 }, line_color);
    }
    let r = if mini { 1.6 } else { 2.4 };
    shape.rounded_rect([last[0] - r, last[1] - r, r * 2.0, r * 2.0], r, line_color)
}
