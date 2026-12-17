//! Fold body slice continuity (`fold-sweep`), single-contact sticky clamp impacts (`sticky-impact`),
//! and final-step / active-target / velocity-integral trajectory checks (`finish-snap`).

use std::collections::HashSet;
use std::fmt::Write as _;

use super::painted::meet;
use super::recording::seen_eff;
use super::witness::{in_frame_range, matches_selector};
use super::{
    AXES, EXITING, Finding, GROWING, LIVE, Recording, Snap, Track, VIRTUAL, on_window, own_edge,
    rule, short, user_input_between,
};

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

fn check_sticky_impact_track(
    rec: &Recording,
    t: &Track,
    range: Option<(usize, usize)>,
    reported: &mut HashSet<(String, usize)>,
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
        if user_input_between(rec, k, k_next) {
            continue;
        }
        let step_in = fs[j].1.rect[1] - fs[j - 1].1.rect[1];
        let step_out = fs[j + 1].1.rect[1] - fs[j].1.rect[1];
        if step_in.abs() >= tol && step_out.abs() <= 0.15 {
            if !reported.insert((t.path.clone(), k)) {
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

fn check_fold_sweeps(
    rec: &Recording,
    sticky_reported: &mut HashSet<(String, usize)>,
    out: &mut Vec<Finding>,
) {
    let size = rec.size;
    let sweep_tol = rule("fold-sweep");

    for fold in &rec.witnesses.folds {
        let containers: Vec<usize> = rec
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &fold.container))
            .map(|(i, _)| i)
            .collect();

        let headers: Vec<usize> = fold
            .header
            .as_deref()
            .map(|hs| {
                rec.tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, hs))
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();

        if fold.check_sticky_impact {
            for &hi in &headers {
                check_sticky_impact_track(
                    rec,
                    &rec.tracks[hi],
                    fold.frames,
                    sticky_reported,
                    out,
                );
            }
        }

        for &ci in &containers {
            let ct = &rec.tracks[ci];
            let rows: Vec<usize> = rec
                .tracks
                .iter()
                .enumerate()
                .filter(|&(ri, rt)| {
                    ri != ci
                        && !headers.contains(&ri)
                        && matches_selector(&rt.path, &rt.semantic_id, &fold.row_selector)
                })
                .map(|(ri, _)| ri)
                .collect();

            let slice_at = |k: usize| -> Option<([f32; 4], f32, f32, f32)> {
                let cs = ct.at(k)?;
                let mut vis = on_window(&cs.vis, size);
                for &hi in &headers {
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
                Some((vis, hidden_above, visible_h, hidden_below))
            };

            let visible_cohort = |k: usize, slice: &[f32; 4]| -> Vec<(usize, Snap)> {
                rows.iter()
                    .filter_map(|&ri| {
                        let s = rec.tracks[ri].at(k)?;
                        if !seen_eff(s, size) {
                            return None;
                        }
                        let inter = meet(&on_window(&s.vis, size), slice);
                        (inter[2] >= 1.0 && inter[3] >= 1.0).then_some((ri, *s))
                    })
                    .collect()
            };

            for &(prev_k, c_prev) in &ct.frames {
                let k = prev_k + 1;
                if k >= rec.frames
                    || k <= rec.start
                    || !in_frame_range(k, fold.frames)
                    || user_input_between(rec, k, k)
                {
                    continue;
                }
                let Some(c_cur) = ct.at(k) else { continue };
                let (Some((s_prev, _, vis_h_prev, _)), Some((s_cur, hid_above, vis_h_cur, hid_below))) =
                    (slice_at(prev_k), slice_at(k))
                else {
                    continue;
                };
                if vis_h_prev < fold.min_body_pt || vis_h_cur < fold.min_body_pt {
                    continue;
                }
                let cohort_prev = visible_cohort(prev_k, &s_prev);
                if cohort_prev.is_empty() {
                    continue;
                }
                let cohort_cur = visible_cohort(k, &s_cur);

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

                // 2. Entire prior cohort vanished before the moving clip covered its span, replaced
                // by distant rows teleported across the slice.
                let surviving_pairs: Vec<(Snap, Snap)> = cohort_prev
                    .iter()
                    .filter_map(|&(ri, sp)| {
                        cohort_cur.iter().find(|&&(rj, _)| rj == ri).map(|&(_, sc)| (sp, sc))
                    })
                    .collect();

                let cohort_span_y = cohort_prev
                    .iter()
                    .map(|(_, s)| s.vis[1] + s.vis[3])
                    .fold(f32::NEG_INFINITY, f32::max)
                    - cohort_prev
                        .iter()
                        .map(|(_, s)| s.vis[1])
                        .fold(f32::INFINITY, f32::min);

                let folding = ((c_cur.flags | c_prev.flags) & (GROWING | EXITING) != 0)
                    || (c_cur.rect[3] - c_prev.rect[3]).abs() > sweep_tol
                    || (vis_h_cur - vis_h_prev).abs() > sweep_tol;

                if folding && surviving_pairs.is_empty() && cohort_span_y > clip_sweep + 4.0 {
                    out.push(Finding {
                        kind: "fold-sweep",
                        element: short(&ct.path),
                        frame: k,
                        detail: format!(
                            "lost entire {}-row visible cohort ({cohort_span_y:.1} pt span) while clip swept only {clip_sweep:.2} pt (visible={vis_h_cur:.1}, hidden_above={hid_above:.1}, hidden_below={hid_below:.1})",
                            cohort_prev.len(),
                        ),
                    });
                    continue;
                }

                // 3. Surviving cohort rows swept across the visible slice much faster than the clip.
                if folding && !surviving_pairs.is_empty() {
                    let max_row_dy = surviving_pairs
                        .iter()
                        .map(|(sp, sc)| sc.rect[1] - sp.rect[1])
                        .max_by(|a, b| a.abs().total_cmp(&b.abs()))
                        .unwrap_or(0.0);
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
}

fn watched_for_finish_snap(rec: &Recording, loops: &HashSet<usize>) -> Vec<usize> {
    if rec.witnesses.finish_snap_all {
        return (0..rec.tracks.len()).filter(|i| !loops.contains(i)).collect();
    }
    let mut ids = HashSet::new();
    for (i, t) in rec.tracks.iter().enumerate() {
        if loops.contains(&i) {
            continue;
        }
        let watched = rec.witnesses.anchors.iter().any(|a| matches_selector(&t.path, &t.semantic_id, &a.selector))
            || rec.witnesses.folds.iter().any(|f| {
                matches_selector(&t.path, &t.semantic_id, &f.container)
                    || f.header.as_deref().is_some_and(|h| matches_selector(&t.path, &t.semantic_id, h))
                    || matches_selector(&t.path, &t.semantic_id, &f.row_selector)
            });
        if watched {
            ids.insert(i);
        }
    }
    let mut sorted: Vec<usize> = ids.into_iter().collect();
    rune_core::sort::sort_usize(&mut sorted);
    sorted
}

#[doc(hidden)] pub fn check(
    rec: &Recording,
    loops: &HashSet<usize>,
    out: &mut Vec<Finding>,
) {
    let mut sticky_reported: HashSet<(String, usize)> = HashSet::new();
    check_fold_sweeps(rec, &mut sticky_reported, out);

    // Sticky-impact on witnessed anchors carrying sticky offset (`stuck != 0`).
    for a in &rec.witnesses.anchors {
        for t in &rec.tracks {
            if matches_selector(&t.path, &t.semantic_id, &a.selector)
                && t.frames.iter().any(|(_, s)| s.stuck.abs() > 0.01)
            {
                check_sticky_impact_track(rec, t, a.frames, &mut sticky_reported, out);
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
                if user_input_between(rec, k_prev, k + 1) {
                    continue;
                }
                if axis == 1 && sticky_reported.contains(&(t.path.clone(), k)) {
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
