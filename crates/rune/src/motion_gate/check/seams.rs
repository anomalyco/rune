//! Retained table/text rewrap and block-promotion regional luma seam checks (`raster-seam`) and
//! graph/diagram connector endpoint port-attachment checks (`detached-edge`).

use crate::color::srgb_encode;

use super::painted::meet;
use super::raster::CELL;
use super::recording::seen_eff;
use super::witness::{EdgePortSpec, RasterSeamSpec, in_frame_range, matches_selector};
use super::{Finding, Recording, Snap, Track, area, on_window, short, user_input_between};

fn count_glyph_lines(t: &Track, k: usize) -> Option<usize> {
    let origins = &t.paint_at(k)?.glyph_px.as_ref()?.origins;
    if origins.is_empty() {
        return None;
    }
    let mut ys: Vec<f32> = origins.iter().map(|o| o[1]).collect();
    ys.sort_unstable_by(f32::total_cmp);
    let mut lines = 1usize;
    let mut last_y = ys[0];
    for &y in &ys[1..] {
        if (y - last_y).abs() >= 4.0 {
            lines += 1;
            last_y = y;
        }
    }
    Some(lines)
}

fn words_len_at(t: &Track, k: usize) -> Option<usize> {
    t.words
        .iter()
        .rfind(|(wk, _)| *wk <= k)
        .map(|(_, w)| w.len())
        .or_else(|| t.text.as_ref().map(String::len))
}

fn future_max_width(rec: &Recording, t: &Track, from_k: usize) -> f32 {
    let horizon = from_k + ((0.6 * rec.hz).round() as usize).max(12);
    let mut max_w = t.at(from_k).map_or(0.0, |s| s.rect[2]);
    if let Some(p) = t.pose_at(from_k) {
        max_w = max_w.max(p.target[2]);
    }
    for &(fk, s) in &t.frames {
        if fk <= from_k {
            continue;
        }
        if fk > horizon || user_input_between(rec, fk, fk) {
            break;
        }
        max_w = max_w.max(s.rect[2]);
    }
    max_w
}

fn srgb_luma01(c: crate::color::Color) -> f32 {
    let r = srgb_encode(c.r.clamp(0.0, 1.0));
    let g = srgb_encode(c.g.clamp(0.0, 1.0));
    let b = srgb_encode(c.b.clamp(0.0, 1.0));
    0.299 * r + 0.587 * g + 0.114 * b
}

fn check_raster_seam(rec: &Recording, spec: &RasterSeamSpec, out: &mut Vec<Finding>) {
    let size = rec.size;
    let matching: Vec<usize> = rec
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &spec.selector))
        .map(|(i, _)| i)
        .collect();

    if matching.is_empty() {
        return;
    }

    // Active visible track representative at frame `k` (supports promotion across rekeyed paths).
    let active_at = |k: usize| -> Option<(usize, Snap)> {
        matching
            .iter()
            .filter_map(|&ti| {
                let s = rec.tracks[ti].at(k)?;
                seen_eff(s, size).then_some((ti, *s))
            })
            .max_by(|(_, a), (_, b)| area(&a.vis).total_cmp(&area(&b.vis)))
    };

    for k in rec.start.max(1)..rec.frames {
        if !in_frame_range(k, spec.frames) || user_input_between(rec, k - 1, k) {
            continue;
        }
        let (Some((ti_prev, prev)), Some((ti_cur, cur))) = (active_at(k - 1), active_at(k)) else {
            continue;
        };
        let (t_prev, t_cur) = (&rec.tracks[ti_prev], &rec.tracks[ti_cur]);

        // 1. Premature wrapped-line collapse before widening column fits replacement lines.
        let words_did_not_shrink = match (words_len_at(t_prev, k - 1), words_len_at(t_cur, k)) {
            (Some(a), Some(b)) => b >= a,
            _ => true,
        };
        if words_did_not_shrink {
            let prev_ink_h = prev.unclipped_ink()[3];
            let cur_ink_h = cur.unclipped_ink()[3];
            let h_drop = prev_ink_h - cur_ink_h;
            let glyph_collapsed = match (count_glyph_lines(t_prev, k - 1), count_glyph_lines(t_cur, k)) {
                (Some(lp), Some(lc)) => lc < lp,
                _ => false,
            };
            let target_w = future_max_width(rec, t_cur, k);
            let still_widening = target_w - cur.rect[2] > 4.0;
            let area_collapsed = prev.rect[2] > 1.0
                && cur.rect[2] > 1.0
                && prev.rect[2] * prev_ink_h > cur.rect[2] * cur_ink_h * 1.25;

            if (h_drop >= spec.line_drop_pt || glyph_collapsed) && (still_widening || area_collapsed) {
                out.push(Finding {
                    kind: "raster-seam",
                    element: short(&t_cur.path),
                    frame: k,
                    detail: format!(
                        "retained text collapsed height {:.1} → {:.1} pt ({:+.1} pt) at presented width {:.2} pt before widening column target {:.2} pt arrived",
                        prev_ink_h, cur_ink_h, -h_drop, cur.rect[2], target_w,
                    ),
                });
                continue;
            }
        }

        // 2. Reprojected retained-clip regional luma jump (excluding newly revealed pixels/cells).
        let dx = cur.rect[0] - prev.rect[0];
        let dy = cur.rect[1] - prev.rect[1];
        if dx.abs() > 64.0 || dy.abs() > 64.0 {
            continue;
        }
        let prev_vis = on_window(&prev.vis, size);
        let cur_vis = on_window(&cur.vis, size);
        let reproj_prev = [prev_vis[0] + dx, prev_vis[1] + dy, prev_vis[2], prev_vis[3]];
        let retained_clip = on_window(&meet(&reproj_prev, &cur_vis), size);
        if retained_clip[2] < 4.0 || retained_clip[3] < 4.0 {
            continue;
        }

        // Prefer true RGBA source pixels when captured via `Run::pixels` / `push_rgba_pixels`.
        if let (Some(Some(lf_prev)), Some(Some(lf_cur))) =
            (rec.luma_frames.get(k - 1), rec.luma_frames.get(k))
            && lf_prev.w == lf_cur.w
            && lf_prev.h == lf_cur.h
            && lf_cur.w > 0
            && lf_cur.h > 0
            && size.0 > 0.0
            && size.1 > 0.0
        {
            let sx = lf_cur.w as f32 / size.0;
            let sy = lf_cur.h as f32 / size.1;
            let x0 = (retained_clip[0] * sx).ceil().max(0.0) as i32;
            let y0 = (retained_clip[1] * sy).ceil().max(0.0) as i32;
            let x1 = ((retained_clip[0] + retained_clip[2]) * sx).floor().min(lf_cur.w as f32) as i32;
            let y1 = ((retained_clip[1] + retained_clip[3]) * sy).floor().min(lf_cur.h as f32) as i32;
            let dx_px = (dx * sx).round() as i32;
            let dy_px = (dy * sy).round() as i32;
            let thresh_u8 = (spec.max_luma_step * 255.0).round() as i32;
            let mut changed_px = 0usize;
            let mut max_diff = 0i32;
            let (w_i, h_i) = (lf_cur.w as i32, lf_cur.h as i32);
            for py in y0..y1.max(y0) {
                let oy = py - dy_px;
                if oy < 0 || oy >= h_i {
                    continue;
                }
                for px in x0..x1.max(x0) {
                    let ox = px - dx_px;
                    if ox < 0 || ox >= w_i {
                        continue;
                    }
                    let c_l = i32::from(lf_cur.luma[(py * w_i + px) as usize]);
                    let p_l = i32::from(lf_prev.luma[(oy * w_i + ox) as usize]);
                    let diff = (c_l - p_l).abs();
                    if diff > thresh_u8 {
                        changed_px += 1;
                        max_diff = max_diff.max(diff);
                    }
                }
            }
            if changed_px >= 8 {
                out.push(Finding {
                    kind: "raster-seam",
                    element: short(&t_cur.path),
                    frame: k,
                    detail: format!(
                        "retained region [{:.1},{:.1},{:.1},{:.1}] stepped luma by up to {max_diff}/255 across {changed_px} source pixels",
                        retained_clip[0], retained_clip[1], retained_clip[2], retained_clip[3],
                    ),
                });
                continue;
            }
        } else if let (Some(Some(g_prev)), Some(Some(g_cur))) =
            (rec.grids.get(k - 1), rec.grids.get(k))
            && g_prev.w == g_cur.w
            && g_prev.h == g_cur.h
        {
            let cx0 = (retained_clip[0] / CELL).floor().max(0.0) as usize;
            let cy0 = (retained_clip[1] / CELL).floor().max(0.0) as usize;
            let cx1 = (((retained_clip[0] + retained_clip[2]) / CELL).ceil() as usize).min(g_cur.w);
            let cy1 = (((retained_clip[1] + retained_clip[3]) / CELL).ceil() as usize).min(g_cur.h);
            let mut stepped_cells = 0usize;
            let mut peak_step = 0.0_f32;
            for cy in cy0..cy1 {
                for cx in cx0..cx1 {
                    let mid_x = (cx as f32 + 0.5) * CELL;
                    let mid_y = (cy as f32 + 0.5) * CELL;
                    if mid_x < retained_clip[0]
                        || mid_x > retained_clip[0] + retained_clip[2]
                        || mid_y < retained_clip[1]
                        || mid_y > retained_clip[1] + retained_clip[3]
                    {
                        continue;
                    }
                    let prev_x = mid_x - dx;
                    let prev_y = mid_y - dy;
                    if prev_x < 0.0 || prev_y < 0.0 {
                        continue;
                    }
                    let pcx = (prev_x / CELL).floor() as usize;
                    let pcy = (prev_y / CELL).floor() as usize;
                    if pcx >= g_prev.w || pcy >= g_prev.h {
                        continue;
                    }
                    let l_cur = srgb_luma01(g_cur.color(cy * g_cur.w + cx));
                    let l_prev = srgb_luma01(g_prev.color(pcy * g_prev.w + pcx));
                    let dl = (l_cur - l_prev).abs();
                    if dl > spec.max_luma_step {
                        stepped_cells += 1;
                        peak_step = peak_step.max(dl);
                    }
                }
            }
            if stepped_cells >= 1 {
                out.push(Finding {
                    kind: "raster-seam",
                    element: short(&t_cur.path),
                    frame: k,
                    detail: format!(
                        "retained region [{:.1},{:.1},{:.1},{:.1}] stepped regional luma by {:.0}/255 across {stepped_cells} cells",
                        retained_clip[0],
                        retained_clip[1],
                        retained_clip[2],
                        retained_clip[3],
                        peak_step * 255.0,
                    ),
                });
            }
        }
    }
}

fn pt_to_rect_dist(p: [f32; 2], r: [f32; 4]) -> f32 {
    let dx = (r[0] - p[0]).max(0.0).max(p[0] - (r[0] + r[2]));
    let dy = (r[1] - p[1]).max(0.0).max(p[1] - (r[1] + r[3]));
    dx.hypot(dy)
}

fn rect_to_rect_dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    let dx = (b[0] - (a[0] + a[2])).max(0.0).max(a[0] - (b[0] + b[2]));
    let dy = (b[1] - (a[1] + a[3])).max(0.0).max(a[1] - (b[1] + b[3]));
    dx.hypot(dy)
}

fn check_edge_port(rec: &Recording, spec: &EdgePortSpec, out: &mut Vec<Finding>) {
    let size = rec.size;
    let find_track = |sel: &str| {
        rec.tracks
            .iter()
            .position(|t| matches_selector(&t.path, &t.semantic_id, sel))
    };
    let (Some(ei), Some(fi), Some(ti)) = (
        find_track(&spec.edge),
        find_track(&spec.from_node),
        find_track(&spec.to_node),
    ) else {
        return;
    };

    let mut span_start: Option<(usize, String)> = None;
    let mut span_last = 0usize;

    for k in rec.start..rec.frames {
        if !in_frame_range(k, spec.frames) {
            continue;
        }
        let (Some(es), Some(fs), Some(ts)) = (
            rec.tracks[ei].at(k),
            rec.tracks[fi].at(k),
            rec.tracks[ti].at(k),
        ) else {
            continue;
        };
        if !seen_eff(es, size) || !seen_eff(fs, size) || !seen_eff(ts, size) {
            continue;
        }
        let scale = rec.scale_at(k);
        let (gap_from_px, gap_to_px) = if let Some([x0, y0, x1, y1]) =
            rec.tracks[ei].pose_at(k).and_then(|p| p.endpoints)
        {
            (
                pt_to_rect_dist([x0, y0], fs.rect) * scale,
                pt_to_rect_dist([x1, y1], ts.rect) * scale,
            )
        } else {
            (
                rect_to_rect_dist(es.rect, fs.rect) * scale,
                rect_to_rect_dist(es.rect, ts.rect) * scale,
            )
        };
        let worst_px = gap_from_px.max(gap_to_px);
        if worst_px > spec.max_gap_px {
            if span_start.is_none() {
                let which = if gap_to_px >= gap_from_px {
                    format!("to {:?} ({:.2} px gap)", short(&rec.tracks[ti].path), gap_to_px)
                } else {
                    format!("from {:?} ({:.2} px gap)", short(&rec.tracks[fi].path), gap_from_px)
                };
                span_start = Some((
                    k,
                    format!(
                        "connector endpoint detached {which} (> {:.2} physical px)",
                        spec.max_gap_px,
                    ),
                ));
            }
            span_last = k;
        } else if let Some((fk, base)) = span_start.take() {
            let detail = if span_last > fk {
                format!("{base} over frames {fk}–{span_last}")
            } else {
                base
            };
            out.push(Finding {
                kind: "detached-edge",
                element: short(&rec.tracks[ei].path),
                frame: fk,
                detail,
            });
        }
    }
    if let Some((fk, base)) = span_start.take() {
        let detail = if span_last > fk {
            format!("{base} over frames {fk}–{span_last}")
        } else {
            base
        };
        out.push(Finding {
            kind: "detached-edge",
            element: short(&rec.tracks[ei].path),
            frame: fk,
            detail,
        });
    }
}

pub(super) fn check(rec: &Recording, out: &mut Vec<Finding>) {
    for spec in &rec.witnesses.raster_seams {
        check_raster_seam(rec, spec, out);
    }
    for spec in &rec.witnesses.edge_ports {
        check_edge_port(rec, spec, out);
    }
}