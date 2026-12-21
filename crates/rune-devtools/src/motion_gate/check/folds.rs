//! Fold body slice continuity (`fold-sweep`), single-contact sticky clamp impacts (`sticky-impact`),
//! and final-step / active-target / velocity-integral trajectory checks (`finish-snap`).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt::Write as _;

use super::painted::meet;
use super::recording::seen_eff;
use super::witness::{in_frame_range, matches_selector};
use super::{
    AXES, EXITING, Finding, GROWING, LIVE, Recording, Snap, Track, VIRTUAL, on_window, own_edge,
    rule, short, strict_frames,
};

fn has_input_in(sorted_inputs: &[usize], a: usize, b: usize) -> bool {
    let pos = sorted_inputs.partition_point(|&k| k < a);
    sorted_inputs.get(pos).is_some_and(|&k| k <= b)
}

fn format_window_strip(t: &Track, center_k: usize, max_frames: usize) -> String {
    let mut s = String::from("[");
    let lo = center_k.saturating_sub(4);
    let hi = (center_k + 4).min(max_frames.saturating_sub(1));
    let mut first = true;
    for fk in lo..=hi {
        if let Some(cur) = t.at(fk) {
            let dy = fk
                .checked_sub(1)
                .and_then(|pk| t.at(pk))
                .map_or(0.0, |p| cur.rect[1] - p.rect[1]);
            if !first {
                s.push_str(", ");
            }
            first = false;
            write!(s, "@{fk}:{:+.2}", dy).ok();
        }
    }
    s.push(']');
    s
}

fn check_sticky_impact_track<'a>(
    rec: &'a Recording,
    t: &'a Track,
    range: Option<(usize, usize)>,
    user_inputs: &[usize],
    reported: &mut HashSet<(&'a str, usize)>,
    out: &mut Vec<Finding>,
) {
    let tol = rule("sticky-impact");
    let fs = &t.frames;
    if fs.len() < 3 {
        return;
    }
    for j in 1..fs.len() - 1 {
        let (k_prev, k, k_next) = (fs[j - 1].0, fs[j].0, fs[j + 1].0);
        if k != k_prev + 1 || k_next != k + 1 || k <= rec.start || !in_frame_range(k, range) {
            continue;
        }
        if !seen_eff(&fs[j - 1].1, rec.size) || !seen_eff(&fs[j].1, rec.size) {
            continue;
        }
        if has_input_in(user_inputs, k, k_next) {
            continue;
        }
        let step_in = fs[j].1.rect[1] - fs[j - 1].1.rect[1];
        let step_out = fs[j + 1].1.rect[1] - fs[j].1.rect[1];
        if step_in.abs() >= tol && step_out.abs() <= 0.15 {
            if !reported.insert((t.path.as_str(), k)) {
                continue;
            }
            let dt_in = rec.dt_at(k);
            let dt_out = rec.dt_at(k_next);
            let v_in = f64::from(step_in) / dt_in;
            let v_out = f64::from(step_out) / dt_out;
            let dv = v_out - v_in;
            let d2v = dv / dt_out;
            let strip = format_window_strip(t, k, rec.frames);
            out.push(Finding {
                kind: "sticky-impact",
                element: short(&t.path),
                frame: k,
                detail: format!(
                    "y {:.2} → {:.2} → {:.2} pt (step {:+.2} → {:+.2} pt, v {:+.1} → {:+.1} pt/s, Δv={:+.1} pt/s, Δ²v={:+.0} pt/s²) ±4f={strip}",
                    fs[j - 1].1.rect[1],
                    fs[j].1.rect[1],
                    fs[j + 1].1.rect[1],
                    step_in,
                    step_out,
                    v_in,
                    v_out,
                    dv,
                    d2v,
                ),
            });
        }
    }
}

fn slice_at(rec: &Recording, cs: &Snap, k: usize, headers: &[usize]) -> ([f32; 4], f32, f32, f32) {
    let size = rec.size;
    let mut vis = on_window(&cs.vis, size);
    for &hi in headers {
        if let Some(hs) = rec.tracks[hi].at(k)
            && seen_eff(hs, size)
        {
            let hv = on_window(&hs.vis, size);
            let h_bot = hv[1] + hv[3];
            if hv[1] <= vis[1] + 2.0 && h_bot > vis[1] {
                let new_top = h_bot.min(vis[1] + vis[3]);
                vis[3] = (vis[1] + vis[3] - new_top).max(0.0);
                vis[1] = new_top;
            }
        }
    }
    let hidden_above = (vis[1] - cs.rect[1]).max(0.0);
    let visible_h = vis[3].max(0.0);
    let hidden_below = ((cs.rect[1] + cs.rect[3]) - (vis[1] + vis[3])).max(0.0);
    (vis, hidden_above, visible_h, hidden_below)
}

fn fill_cohort(
    rec: &Recording,
    fold_rows: &[usize],
    skip_ci: usize,
    k: usize,
    slice: &[f32; 4],
    out: &mut Vec<(usize, [f32; 3])>,
) {
    out.clear();
    let size = rec.size;
    for &ri in fold_rows {
        if ri == skip_ci {
            continue;
        }
        let Some(s) = rec.tracks[ri].at(k) else {
            continue;
        };
        if !seen_eff(s, size) {
            continue;
        }
        let inter = meet(&on_window(&s.vis, size), slice);
        if inter[2] >= 1.0 && inter[3] >= 1.0 {
            out.push((ri, [s.rect[1], s.vis[1], s.vis[3]]));
        }
    }
}

/// Two-pointer merge over strictly ascending `(track_idx, [rect_y, vis_y, vis_h])` cohorts
/// (order guaranteed because `fold_rows` walks `rec.tracks.iter().enumerate()`). Returns `None`
/// when no row survived, or the surviving row's `rect_y` delta with the largest `|dy|` (last
/// match wins ties, matching `Iterator::max_by` with `f32::total_cmp`).
fn merge_max_row_dy(
    cohort_prev: &[(usize, [f32; 3])],
    cohort_cur: &[(usize, [f32; 3])],
) -> Option<f32> {
    debug_assert!(cohort_prev.windows(2).all(|w| w[0].0 < w[1].0));
    debug_assert!(cohort_cur.windows(2).all(|w| w[0].0 < w[1].0));
    let (mut pi, mut qi) = (0usize, 0usize);
    let mut max_row_dy: Option<f32> = None;
    while pi < cohort_prev.len() && qi < cohort_cur.len() {
        match cohort_prev[pi].0.cmp(&cohort_cur[qi].0) {
            Ordering::Less => pi += 1,
            Ordering::Greater => qi += 1,
            Ordering::Equal => {
                let dy = cohort_cur[qi].1[0] - cohort_prev[pi].1[0];
                if max_row_dy
                    .is_none_or(|best| best.abs().total_cmp(&dy.abs()) != Ordering::Greater)
                {
                    max_row_dy = Some(dy);
                }
                pi += 1;
                qi += 1;
            }
        }
    }
    max_row_dy
}

fn check_fold_sweeps<'a>(
    rec: &'a Recording,
    user_inputs: &[usize],
    sticky_reported: &mut HashSet<(&'a str, usize)>,
    out: &mut Vec<Finding>,
) {
    let sweep_tol = rule("fold-sweep");
    let mut containers: Vec<usize> = Vec::new();
    let mut headers: Vec<usize> = Vec::new();
    let mut fold_rows: Vec<usize> = Vec::new();
    let mut cohort_prev: Vec<(usize, [f32; 3])> = Vec::new();
    let mut cohort_cur: Vec<(usize, [f32; 3])> = Vec::new();

    for fold in &rec.witnesses.folds {
        containers.clear();
        containers.extend(
            rec.tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &fold.container))
                .map(|(i, _)| i),
        );

        headers.clear();
        if let Some(hs) = fold.header.as_deref() {
            headers.extend(
                rec.tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, hs))
                    .map(|(i, _)| i),
            );
        }

        if fold.check_sticky_impact {
            for &hi in &headers {
                check_sticky_impact_track(
                    rec,
                    &rec.tracks[hi],
                    fold.frames,
                    user_inputs,
                    sticky_reported,
                    out,
                );
            }
        }

        if containers.is_empty() {
            continue;
        }

        fold_rows.clear();
        let mut hi_cursor = 0usize;
        for (ri, rt) in rec.tracks.iter().enumerate() {
            while hi_cursor < headers.len() && headers[hi_cursor] < ri {
                hi_cursor += 1;
            }
            if headers.get(hi_cursor) == Some(&ri) {
                continue;
            }
            if matches_selector(&rt.path, &rt.semantic_id, &fold.row_selector) {
                fold_rows.push(ri);
            }
        }

        for &ci in &containers {
            let ct = &rec.tracks[ci];
            let strict = strict_frames(&ct.frames);
            let mut cached_cohort_k: Option<usize> = None;

            for (fi, (prev_k, c_prev)) in ct.frames.iter().enumerate() {
                let prev_k = *prev_k;
                let Some(k) = prev_k.checked_add(1) else {
                    continue;
                };
                if k >= rec.frames
                    || k <= rec.start
                    || !in_frame_range(k, fold.frames)
                    || has_input_in(user_inputs, k, k)
                {
                    continue;
                }
                let c_cur = if strict {
                    ct.frames.get(fi + 1).filter(|f| f.0 == k).map(|f| &f.1)
                } else {
                    ct.at(k)
                };
                let Some(c_cur) = c_cur else {
                    continue;
                };
                let cs_prev = if strict { Some(c_prev) } else { ct.at(prev_k) };
                let Some(cs_prev) = cs_prev else {
                    continue;
                };
                let (s_prev, _, vis_h_prev, _) = slice_at(rec, cs_prev, prev_k, &headers);
                let (s_cur, hid_above, vis_h_cur, hid_below) = slice_at(rec, c_cur, k, &headers);
                if vis_h_prev < fold.min_body_pt || vis_h_cur < fold.min_body_pt {
                    continue;
                }
                if strict && cached_cohort_k == Some(prev_k) {
                    std::mem::swap(&mut cohort_prev, &mut cohort_cur);
                    cached_cohort_k = None;
                } else {
                    fill_cohort(rec, &fold_rows, ci, prev_k, &s_prev, &mut cohort_prev);
                }
                if cohort_prev.is_empty() {
                    continue;
                }
                fill_cohort(rec, &fold_rows, ci, k, &s_cur, &mut cohort_cur);
                if strict {
                    cached_cohort_k = Some(k);
                }

                let clip_top_step = (s_cur[1] - s_prev[1]).abs();
                let clip_bot_step = ((s_cur[1] + s_cur[3]) - (s_prev[1] + s_prev[3])).abs();
                let clip_sweep = clip_top_step.max(clip_bot_step).max((vis_h_cur - vis_h_prev).abs());

                // 1. Empty visible body while clip still spans open content.
                if cohort_cur.is_empty() {
                    out.push(Finding {
                        kind: "fold-sweep",
                        element: short(&ct.path),
                        frame: k,
                        detail: format!(
                            "visible fold body ({vis_h_cur:.1} pt open; hidden_above={hid_above:.1}, hidden_below={hid_below:.1}) emptied all {} cohort rows in one frame (clip_sweep={clip_sweep:.2} pt)",
                            cohort_prev.len(),
                        ),
                    });
                    continue;
                }

                let folding = ((c_cur.flags | c_prev.flags) & (GROWING | EXITING) != 0)
                    || (c_cur.rect[3] - c_prev.rect[3]).abs() > sweep_tol
                    || (vis_h_cur - vis_h_prev).abs() > sweep_tol;
                if !folding {
                    continue;
                }

                // 2. Entire prior cohort vanished before the moving clip covered its span, replaced
                // by distant rows teleported across the slice.
                let Some(max_row_dy) = merge_max_row_dy(&cohort_prev, &cohort_cur) else {
                    let (mut top, mut bot) = (f32::INFINITY, f32::NEG_INFINITY);
                    for &(_, [_, vis_y, vis_h]) in &cohort_prev {
                        bot = bot.max(vis_y + vis_h);
                        top = top.min(vis_y);
                    }
                    let cohort_span_y = bot - top;
                    if cohort_span_y > clip_sweep + 4.0 {
                        out.push(Finding {
                            kind: "fold-sweep",
                            element: short(&ct.path),
                            frame: k,
                            detail: format!(
                                "lost entire {}-row visible cohort ({cohort_span_y:.1} pt span) while clip swept only {clip_sweep:.2} pt (visible={vis_h_cur:.1}, hidden_above={hid_above:.1}, hidden_below={hid_below:.1})",
                                cohort_prev.len(),
                            ),
                        });
                    }
                    continue;
                };

                // 3. Surviving cohort rows swept across the visible slice much faster than the clip.
                if max_row_dy.abs() > clip_sweep + 24.0 && max_row_dy.abs() > 40.0 {
                    out.push(Finding {
                        kind: "fold-sweep",
                        element: short(&ct.path),
                        frame: k,
                        detail: format!(
                            "inner cohort swept {:+.2} pt while visible clip moved {clip_sweep:.2} pt (visible={vis_h_cur:.1}, hidden_above={hid_above:.1}, hidden_below={hid_below:.1})",
                            max_row_dy,
                        ),
                    });
                }
            }
        }
    }
}

fn watched_for_finish_snap(rec: &Recording, loops: &HashSet<usize>) -> Vec<usize> {
    if rec.witnesses.finish_snap_all {
        return (0..rec.tracks.len())
            .filter(|i| loops.is_empty() || !loops.contains(i))
            .collect();
    }
    let mut ids = Vec::new();
    for (i, t) in rec.tracks.iter().enumerate() {
        if !loops.is_empty() && loops.contains(&i) {
            continue;
        }
        let watched = rec.witnesses.anchors.iter().any(|a| matches_selector(&t.path, &t.semantic_id, &a.selector))
            || rec.witnesses.folds.iter().any(|f| {
                matches_selector(&t.path, &t.semantic_id, &f.container)
                    || f.header.as_deref().is_some_and(|h| matches_selector(&t.path, &t.semantic_id, h))
                    || matches_selector(&t.path, &t.semantic_id, &f.row_selector)
            });
        if watched {
            ids.push(i);
        }
    }
    ids
}

#[doc(hidden)] pub fn check(
    rec: &Recording,
    loops: &HashSet<usize>,
    out: &mut Vec<Finding>,
) {
    let mut user_inputs: Vec<usize> = rec
        .inputs
        .iter()
        .filter(|(_, what)| !what.starts_with("event"))
        .map(|(k, _)| *k)
        .collect();
    if user_inputs.len() > 1 && !user_inputs.is_sorted() {
        rune_core::sort::sort_usize(&mut user_inputs);
    }
    user_inputs.dedup();

    let mut sticky_reported: HashSet<(&str, usize)> = HashSet::new();
    check_fold_sweeps(rec, &user_inputs, &mut sticky_reported, out);

    // Sticky-impact on witnessed anchors carrying sticky offset (`stuck != 0`).
    for a in &rec.witnesses.anchors {
        for t in &rec.tracks {
            if matches_selector(&t.path, &t.semantic_id, &a.selector)
                && t.frames.iter().any(|(_, s)| s.stuck.abs() > 0.01)
            {
                check_sticky_impact_track(rec, t, a.frames, &user_inputs, &mut sticky_reported, out);
            }
        }
    }

    // `finish-snap` on watched tracks.
    let snap_tol = rule("finish-snap");
    for ti in watched_for_finish_snap(rec, loops) {
        let t = &rec.tracks[ti];
        let fs = &t.frames;
        if fs.len() < 3 {
            continue;
        }
        for axis in 0..4 {
            for j in 1..fs.len() {
                let (k_prev, k) = (fs[j - 1].0, fs[j].0);
                if k != k_prev + 1 || k <= rec.start {
                    continue;
                }
                let (prev, cur) = (&fs[j - 1].1, &fs[j].1);
                if (prev.flags | cur.flags) & (VIRTUAL | LIVE) != 0
                    || !seen_eff(prev, rec.size)
                    || !seen_eff(cur, rec.size)
                {
                    continue;
                }
                if has_input_in(&user_inputs, k_prev, k + 1) {
                    continue;
                }
                if axis == 1 && sticky_reported.contains(&(t.path.as_str(), k)) {
                    continue;
                }

                let step = own_edge(cur, axis) - own_edge(prev, axis);
                let dt = rec.dt_at(k);
                let prev_step = (j >= 2 && fs[j - 1].0 == fs[j - 2].0 + 1)
                    .then(|| own_edge(prev, axis) - own_edge(&fs[j - 2].1, axis));
                let next_step = (j + 1 < fs.len() && fs[j + 1].0 == k + 1)
                    .then(|| own_edge(&fs[j + 1].1, axis) - own_edge(cur, axis));
                let next2_step = (j + 2 < fs.len() && fs[j + 2].0 == k + 2)
                    .then(|| own_edge(&fs[j + 2].1, axis) - own_edge(&fs[j + 1].1, axis));

                let v_cur = f64::from(step) / dt;
                let v_prev = prev_step.map_or(0.0, |ps| f64::from(ps) / rec.dt_at(k_prev));
                let dv = v_cur - v_prev;
                let d2v = dv / dt;

                // 1. Final moving step > 2 pt into rest.
                let came_from_motion = prev_step.is_some_and(|ps| ps.abs() >= 0.25 && ps.signum() == step.signum());
                let settled_after = next_step.is_some_and(|ns| ns.abs() <= 0.05)
                    && next2_step.unwrap_or(0.0).abs() <= 0.05;
                if came_from_motion && settled_after && step.abs() > snap_tol {
                    let dt_out = rec.dt_at(k + 1);
                    let dv_stop = -v_cur;
                    let d2v_stop = dv_stop / dt_out;
                    out.push(Finding {
                        kind: "finish-snap",
                        element: short(&t.path),
                        frame: k,
                        detail: format!(
                            "{} final step {:+.3} pt to rest (> {snap_tol:.1} pt; v {:+.1} → 0.0 pt/s, Δv={:+.1} pt/s, Δ²v={:+.0} pt/s²)",
                            AXES[axis], step, v_cur, dv_stop, d2v_stop,
                        ),
                    });
                    continue;
                }

                // 2. Active-target opposition (> 0.5 pt away from active target) & velocity-curve
                // integration residual (> 0.5 pt) on the same spring epoch.
                if let (Some(pp), Some(cp)) = (t.pose_at(k_prev), t.pose_at(k))
                    && pp.spring_id != 0
                    && cp.spring_id != 0
                    && pp.transition_epoch == cp.transition_epoch
                    && cp.last_retarget != Some(k)
                    && (cur.stuck - prev.stuck).abs() < 1e-3
                {
                    let to_target = cp.target[axis] - prev.rect[axis];
                    if to_target.abs() > 0.5 && step * to_target.signum() < -0.5 {
                        out.push(Finding {
                            kind: "finish-snap",
                            element: short(&t.path),
                            frame: k,
                            detail: format!(
                                "{} reversed {:+.3} pt opposite active target {:.3} (from {:.3}, Δv={:+.1} pt/s, Δ²v={:+.0} pt/s²)",
                                AXES[axis], step, cp.target[axis], prev.rect[axis], dv, d2v,
                            ),
                        });
                        continue;
                    }
                    if pp.velocity[axis].abs() > 1.0 || cp.velocity[axis].abs() > 1.0 {
                        let integrated = 0.5 * (pp.velocity[axis] + cp.velocity[axis]) * (dt as f32);
                        let err = step - integrated;
                        if err.abs() > 0.5 {
                            out.push(Finding {
                                kind: "finish-snap",
                                element: short(&t.path),
                                frame: k,
                                detail: format!(
                                    "{} step {:+.3} pt departed from integrated velocity curve {:+.3} pt by {:+.3} pt (Δv={:+.1} pt/s, Δ²v={:+.0} pt/s²)",
                                    AXES[axis], step, integrated, err, dv, d2v,
                                ),
                            });
                        }
                    }
                }
            }
        }
    }
}
